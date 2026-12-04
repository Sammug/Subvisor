package dev.helm.jetbrains.daemon

import dev.helm.jetbrains.rpc.DaemonDiscovery
import dev.helm.protocol.AgentOrigin
import dev.helm.protocol.AgentState
import dev.helm.protocol.AgentSummary
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds

class DaemonLauncherTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private lateinit var home: File
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    @Before
    fun setUp() {
        home = tmp.newFolder("helm-home")
    }

    @After
    fun tearDown() {
        // Kill any fake daemon a test left behind.
        File(home, "daemon.json").takeIf { it.exists() }?.readText()
            ?.let { Regex("\"pid\":(\\d+)").find(it) }?.groupValues?.get(1)?.toLong()
            ?.let { ProcessHandle.of(it).ifPresent { h -> h.destroyForcibly() } }
    }

    private fun script(body: String): File = tmp.newFile("helmd-fake").apply {
        writeText("#!/bin/sh\n$body\n")
        setExecutable(true)
    }

    private fun launcher(
        helmd: File,
        timeout: Duration,
        agents: List<AgentSummary> = emptyList(),
        confirm: suspend (Int) -> Boolean = { true },
    ) = DaemonLauncher(
        scope = scope,
        discovery = DaemonDiscovery(env = { if (it == "HELM_HOME") home.path else null }, userHome = { tmp.root.path }),
        helmdSetting = { helmd.path },
        findOnPath = { null },
        agents = { agents },
        confirmStop = confirm,
        timeout = timeout,
    )

    private fun agent(state: AgentState) = AgentSummary(
        agentId = "a_${state.value}", cwd = "/x", hasPid = false, lastActivity = "2026-01-01T00:00:00Z",
        origin = AgentOrigin.Helm, pendingApprovals = 0, queuedMessages = 0, state = state, title = "t",
    )

    /** Writes the discovery file after [delay] seconds, then stays alive like a daemon. */
    private fun writesDiscoveryAfter(delay: Int) =
        script("sleep $delay; echo \"{\\\"port\\\":1,\\\"token\\\":\\\"t\\\",\\\"pid\\\":\$\$,\\\"version\\\":\\\"0\\\"}\" > \"\$HELM_HOME/daemon.json\"; exec sleep 60")

    @Test
    fun start_waits_for_discovery() = runBlocking {
        val l = launcher(writesDiscoveryAfter(1), timeout = 10.seconds)
        val result = l.start()
        assertTrue(result.exceptionOrNull()?.message, result.isSuccess)
        assertTrue(File(home, "daemon.json").exists())
        assertFalse(l.starting.value)
    }

    @Test
    fun start_times_out_with_log_path() = runBlocking {
        val l = launcher(script("echo oops; exec sleep 60"), timeout = 1.seconds)
        val result = l.start()
        val msg = result.exceptionOrNull()?.message
        assertTrue(msg, result.isFailure)
        assertTrue(msg, msg!!.contains("helmd.log"))
        // Output of the child is appended to the log.
        assertEquals("oops\n", File(home, "helmd.log").readText())
        Unit
    }

    @Test
    fun start_fails_fast_when_process_exits() = runBlocking {
        val result = launcher(script("echo boom >&2; exit 3"), timeout = 10.seconds).start()
        val msg = result.exceptionOrNull()?.message
        assertTrue(msg, msg!!.contains("code 3") && msg.contains("helmd.log"))
    }

    @Test
    fun start_without_helmd_fails() = runBlocking {
        val result = launcher(File(tmp.root, "missing"), timeout = 1.seconds).start()
        assertTrue(result.isFailure)
    }

    @Test
    fun stop_sends_sigterm_and_confirms_only_for_active_agents() = runBlocking {
        val l = launcher(writesDiscoveryAfter(0), timeout = 10.seconds, agents = listOf(agent(AgentState.Completed)))
        assertTrue(l.start().isSuccess)
        val pid = Regex("\"pid\":(\\d+)").find(File(home, "daemon.json").readText())!!.groupValues[1].toLong()
        l.stop(confirmIfAgents = true) // only a completed agent: no confirmation needed
        assertFalse(ProcessHandle.of(pid).map { it.isAlive }.orElse(false))
    }

    @Test
    fun stop_declined_leaves_daemon_running() = runBlocking {
        var asked = 0
        val l = launcher(writesDiscoveryAfter(0), timeout = 10.seconds,
            agents = listOf(agent(AgentState.Running)), confirm = { asked = it; false })
        assertTrue(l.start().isSuccess)
        val pid = Regex("\"pid\":(\\d+)").find(File(home, "daemon.json").readText())!!.groupValues[1].toLong()
        l.stop(confirmIfAgents = true)
        assertEquals(1, asked)
        assertTrue(ProcessHandle.of(pid).map { it.isAlive }.orElse(false))
        l.stop(confirmIfAgents = false) // no confirmation asked
        assertEquals(1, asked)
        assertFalse(ProcessHandle.of(pid).map { it.isAlive }.orElse(false))
    }

    @Test
    fun real_helmd_starts_and_stops() = runBlocking {
        val helmd = File(System.getProperty("helm.protocolDir"), "../daemon/target/debug/helmd").canonicalFile
        org.junit.Assume.assumeTrue("build helmd first: cargo build -p helmd", helmd.canExecute())
        val l = launcher(helmd, timeout = 10.seconds)
        assertTrue(l.start().exceptionOrNull()?.message, l.start().isSuccess)
        val pid = Regex("\"pid\":(\\d+)").find(File(home, "daemon.json").readText())!!.groupValues[1].toLong()
        assertTrue(ProcessHandle.of(pid).map { it.isAlive }.orElse(false))
        l.stop(confirmIfAgents = false)
        assertFalse(ProcessHandle.of(pid).map { it.isAlive }.orElse(false))
    }
}
