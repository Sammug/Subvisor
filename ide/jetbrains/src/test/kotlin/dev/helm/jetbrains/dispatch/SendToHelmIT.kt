package dev.helm.jetbrains.dispatch

import dev.helm.jetbrains.rpc.HelmConnection
import dev.helm.jetbrains.rpc.TestDaemon
import dev.helm.jetbrains.rpc.call
import dev.helm.protocol.AgentOrigin
import dev.helm.protocol.Diagnostic
import dev.helm.protocol.DispatchContext
import dev.helm.protocol.DispatchParams
import dev.helm.protocol.DispatchResult
import dev.helm.protocol.Selection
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

/** *Send to Helm…*'s dispatch against the real `helm serve --enable-fake`, in a folder that is not a git repository. */
class SendToHelmIT {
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
        val conn = HelmConnection(scope, daemon.discovery)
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
        assertEquals(AgentOrigin.Helm, agent.origin)
        assertEquals(dir.canonicalPath, File(agent.cwd).canonicalPath)
        assertNull("ran in place", agent.worktreePath)
    }
}
