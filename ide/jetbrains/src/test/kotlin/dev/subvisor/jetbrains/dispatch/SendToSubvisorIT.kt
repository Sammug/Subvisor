package dev.subvisor.jetbrains.dispatch

import dev.subvisor.jetbrains.rpc.SubvisorConnection
import dev.subvisor.jetbrains.rpc.TestDaemon
import dev.subvisor.jetbrains.rpc.call
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.Diagnostic
import dev.subvisor.protocol.DispatchContext
import dev.subvisor.protocol.DispatchParams
import dev.subvisor.protocol.DispatchResult
import dev.subvisor.protocol.Selection
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File
import kotlin.time.Duration.Companion.seconds

/** *Send to Subvisor…*'s dispatch against the real `subvisor serve --enable-fake`, in a folder that is not a git repository. */
class SendToSubvisorIT {
    @get:Rule
    val tmp = TemporaryFolder()

    private lateinit var daemon: TestDaemon
    private lateinit var scope: CoroutineScope

    @Before
    fun setUp() {
        daemon = TestDaemon(tmp)
        scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    }

    @After
    fun tearDown() {
        scope.cancel()
        daemon.close()
    }

    @Test
    fun dispatch_not_a_repo_offers_retry_without_worktree(): Unit = runBlocking {
        val info = daemon.start()
        val conn = SubvisorConnection(scope, daemon.discovery)
        TestDaemon.connected(conn, info.pid)
        val dir = tmp.newFolder("not-a-repo")
        var asked = 0
        val sent = mutableListOf<DispatchParams>()
        val flow = DispatchFlow(
            call = { p -> sent += p; conn.call<DispatchParams, DispatchResult>("task.dispatch", p) },
            askRunWithoutWorktree = { asked++; true },
        )
        val params = DispatchParams(
            context = DispatchContext(
                branch = null,
                diagnostics = listOf(Diagnostic(line = 3, message = "Expression expected", severity = "error")),
                file = "Main.kt",
                selection = Selection(endLine = 4, startLine = 2, text = "a\nb\nc"),
            ),
            cwd = dir.path,
            prompt = "fix it",
            provider = "fake",
            worktree = true,
        )

        val result = flow.dispatch(params)

        assertNotNull(result)
        assertEquals(1, asked)
        assertEquals(listOf(true, false), sent.map { it.worktree })
        val agent = withTimeout(5.seconds) { conn.agents.first { it[result!!.agentId]?.cwd?.isNotEmpty() == true } }
            .getValue(result!!.agentId)
        assertEquals(AgentOrigin.Subvisor, agent.origin)
        assertEquals(dir.canonicalPath, File(agent.cwd).canonicalPath)
        assertNull("ran in place", agent.worktreePath)
    }
}
