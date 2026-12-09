package dev.subvisor.jetbrains.daemon

import dev.subvisor.jetbrains.rpc.DaemonDiscovery
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.AgentSummary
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
    private val strays = mutableListOf<Process>()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    @Before
    fun setUp() {
        home = tmp.newFolder("subvisor-home")
    }

    @After
    fun tearDown() {
        // Kill any fake daemon a test left behind.
        File(home, "fake.pid").takeIf { it.exists() }?.readText()?.trim()?.toLongOrNull()
            ?.let { ProcessHandle.of(it).ifPresent { h -> h.destroyForcibly() } }
        strays.forEach { it.destroyForcibly() }
        File(home, "daemon.json").takeIf { it.exists() }?.readText()
            ?.let { Regex("\"pid\":(\\d+)").find(it) }?.groupValues?.get(1)?.toLong()
            ?.let { ProcessHandle.of(it).ifPresent { h -> h.destroyForcibly() } }
    }

    private val sleepBin: File by lazy {
        File(tmp.newFolder("bin"), "subvisor").also { File("/bin/sleep").copyTo(it); it.setExecutable(true)
            // macOS kills a copied platform binary whose signature no longer matches: re-sign ad hoc.
            if (File("/usr/bin/codesign").exists()) {
                ProcessBuilder("/usr/bin/codesign", "-s", "-", "-f", it.path).redirectErrorStream(true).start().waitFor()
            }
        }
    }

    private fun script(body: String): File = tmp.newFile("subvisor-fake").apply {
        writeText("#!/bin/sh\n$body\n")
        setExecutable(true)
    }

    private fun launcher(
        subvisor: File,
        timeout: Duration,
        agents: List<AgentSummary> = emptyList(),
        confirm: suspend (Int) -> Boolean = { true },
        awaitConnected: suspend () -> Unit = {},
    ) = DaemonLauncher(
        scope = scope,
        discovery = DaemonDiscovery(env = { if (it == "SUBVISOR_HOME") home.path else null }, userHome = { tmp.root.path }),
        subvisorSetting = { subvisor.path },
        findOnPath = { null },
        agents = { agents },
        confirmStop = confirm,
        timeout = timeout,
        awaitConnected = awaitConnected,
    )

    private fun agent(state: AgentState, origin: AgentOrigin = AgentOrigin.Subvisor) = AgentSummary(
        agentId = "a_${state.value}_${origin.value}", cwd = "/x", hasPid = false, lastActivity = "2026-01-01T00:00:00Z",
        origin = origin, pendingApprovals = 0, queuedMessages = 0, state = state, title = "t",
    )

    /** Writes the discovery file after [delay] seconds, then stays alive like a daemon. */
    private fun writesDiscoveryAfter(delay: Int) = script(
        "sleep $delay; " +
            "echo \"{\\\"port\\\":1,\\\"token\\\":\\\"t\\\",\\\"pid\\\":\$\$,\\\"version\\\":\\\"0\\\"}\" > \"\$SUBVISOR_HOME/daemon.json\"; exec ${sleepBin.path} 60",
    )

    @Test
    fun start_waits_for_discovery() = runBlocking {
        val l = launcher(writesDiscoveryAfter(1), timeout = 10.seconds)
        val result = l.start()
        assertTrue(result.exceptionOrNull()?.message, result.isSuccess)
        assertTrue(File(home, "daemon.json").exists())
        assertFalse(l.starting.value)
    }

    /** "Subvisor: Starting…" lasts until the plugin is connected, not just until the discovery file exists. */
    @Test
    fun starting_lasts_until_connected() = runBlocking {
        val seen = mutableListOf<Boolean>()
        lateinit var l: DaemonLauncher
        l = launcher(writesDiscoveryAfter(0), timeout = 10.seconds, awaitConnected = { seen += l.starting.value })
        assertTrue(l.start().isSuccess)
        assertEquals("waited for the connection once, while still starting", listOf(true), seen)
        assertFalse(l.starting.value)
    }

    @Test
    fun start_times_out_with_log_path() = runBlocking {
        val l = launcher(script("echo \$\$ > \"\$SUBVISOR_HOME/fake.pid\"; echo oops; exec sleep 60"), timeout = 1.seconds)
        val result = l.start()
        val msg = result.exceptionOrNull()?.message
        assertTrue(msg, result.isFailure)
        assertTrue(msg, msg!!.contains("daemon.log"))
        // Output of the child is appended to the log.
        assertEquals("oops\n", File(home, "daemon.log").readText())
        Unit
    }

    @Test
    fun start_fails_fast_when_process_exits() = runBlocking {
        val result = launcher(script("echo boom >&2; exit 3"), timeout = 10.seconds).start()
        val msg = result.exceptionOrNull()?.message
        assertTrue(msg, msg!!.contains("code 3") && msg.contains("daemon.log"))
    }

    @Test
    fun start_without_subvisor_fails() = runBlocking {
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

    /** Stopping Subvisor doesn't end terminal sessions: only Subvisor-run agents count for the confirmation. */
    @Test
    fun stop_confirmation_counts_subvisor_run_agents_only() = runBlocking {
        val asked = mutableListOf<Int>()
        val daemon = writesDiscoveryAfter(0)
        val terminalOnly = launcher(daemon, timeout = 10.seconds,
            agents = listOf(agent(AgentState.Running, AgentOrigin.Terminal)), confirm = { asked += it; false })
        assertTrue(terminalOnly.start().isSuccess)
        terminalOnly.stop(confirmIfAgents = true)
        assertEquals("no confirmation for terminal sessions", emptyList<Int>(), asked)

        val both = launcher(daemon, timeout = 10.seconds,
            agents = listOf(agent(AgentState.Running, AgentOrigin.Terminal), agent(AgentState.Idle)), confirm = { asked += it; false })
        assertTrue(both.start().isSuccess)
        both.stop(confirmIfAgents = true)
        assertEquals(listOf(1), asked)
    }

    @Test
    fun real_daemon_starts_and_stops() = runBlocking {
        val subvisor = File(System.getProperty("subvisor.protocolDir"), "../daemon/target/debug/subvisor").canonicalFile
        org.junit.Assume.assumeTrue("build subvisor first: cargo build -p subvisor", subvisor.canExecute())
        val l = launcher(subvisor, timeout = 10.seconds)
        val started = l.start()
        assertTrue(started.exceptionOrNull()?.message, started.isSuccess)
        val pid = Regex("\"pid\":(\\d+)").find(File(home, "daemon.json").readText())!!.groupValues[1].toLong()
        assertTrue(ProcessHandle.of(pid).map { it.isAlive }.orElse(false))
        l.stop(confirmIfAgents = false)
        assertFalse(ProcessHandle.of(pid).map { it.isAlive }.orElse(false))
    }

    private fun unrelatedProcess(): Process = ProcessBuilder("/bin/sleep", "60").start().also { strays += it }

    private fun writeDiscovery(pid: Long) =
        File(home, "daemon.json").writeText("""{"port":1,"token":"t","pid":$pid,"version":"0"}""")

    @Test
    fun stale_file_with_reused_pid_is_not_running_and_start_spawns() = runBlocking {
        val other = unrelatedProcess()
        writeDiscovery(other.pid())
        val result = launcher(writesDiscoveryAfter(0), timeout = 10.seconds).start()
        assertTrue(result.exceptionOrNull()?.message, result.isSuccess)
        val pid = Regex("\"pid\":(\\d+)").find(File(home, "daemon.json").readText())!!.groupValues[1].toLong()
        assertTrue("a new daemon was spawned", pid != other.pid())
        assertTrue(other.isAlive)
    }

    @Test
    fun stop_does_not_signal_a_non_daemon_process() = runBlocking {
        val other = unrelatedProcess()
        writeDiscovery(other.pid())
        launcher(sleepBin, timeout = 1.seconds).stop(confirmIfAgents = false)
        assertTrue("unrelated process must survive", other.isAlive)
    }
}
