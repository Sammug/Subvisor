package dev.subvisor.jetbrains.dispatch

import com.intellij.openapi.util.Disposer
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import dev.subvisor.jetbrains.rpc.RpcException
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.AgentSummary
import dev.subvisor.protocol.Diagnostic
import dev.subvisor.protocol.DispatchContext
import dev.subvisor.protocol.DispatchParams
import dev.subvisor.protocol.DispatchResult
import dev.subvisor.protocol.Selection
import kotlinx.coroutines.runBlocking

/** The dispatch dialog's defaults and input, and the `NOT_A_REPO` retry. */
class DispatchDialogTest : BasePlatformTestCase() {
    private fun agent(
        origin: AgentOrigin = AgentOrigin.Subvisor,
        state: AgentState = AgentState.Running,
        repoRoot: String? = "/p/app",
    ) = AgentSummary(
        agentId = "ag_1",
        cwd = "/p/app",
        hasPid = true,
        lastActivity = "2026-12-04T10:00:00Z",
        origin = origin,
        pendingApprovals = 0,
        queuedMessages = 0,
        repoRoot = repoRoot,
        state = state,
        title = "t",
    )

    private val roots = setOf("/p/app")

    /** `task.dispatch` timing out doesn't mean it failed: don't invite a retry (it would start a second agent). */
    fun test_dispatch_timeout_copy() {
        val timeout = dispatchFailure(dev.subvisor.jetbrains.rpc.RpcTimeout("task.dispatch", kotlin.time.Duration.parse("60s")))
        assertEquals("Subvisor is still working; the agent will appear in the Subvisor tool window", timeout.message)
        assertFalse(timeout.error)
        val other = dispatchFailure(RpcException(-32006, "invalid cwd", null))
        assertEquals("invalid cwd", other.message)
        assertTrue(other.error)
    }

    fun test_worktree_default_on_when_other_agent_active() {
        assertTrue(worktreeDefault(listOf(agent()), roots))
        assertTrue("idle counts as active", worktreeDefault(listOf(agent(state = AgentState.Idle)), roots))
        assertTrue("awaiting approval", worktreeDefault(listOf(agent(state = AgentState.AwaitingApproval)), roots))
        assertTrue("any of the root's spellings", worktreeDefault(listOf(agent(repoRoot = "/private/p/app")), setOf("/p/app", "/private/p/app")))
        assertTrue("trailing slash", worktreeDefault(listOf(agent(repoRoot = "/p/app/")), roots))
    }

    fun test_worktree_default_off_when_none() {
        assertFalse(worktreeDefault(emptyList(), roots))
        assertFalse("finished", worktreeDefault(AgentState.entries.filter { it in FINISHED }.map { agent(state = it) }, roots))
        assertFalse("terminal session", worktreeDefault(listOf(agent(origin = AgentOrigin.Terminal)), roots))
        assertFalse("another repo", worktreeDefault(listOf(agent(repoRoot = "/p/other")), roots))
        assertFalse("repo unknown", worktreeDefault(listOf(agent(repoRoot = null)), roots))
        assertFalse("not a repo (no Git4Idea root)", worktreeDefault(listOf(agent()), emptySet()))
    }

    fun test_dialog_defaults_and_input() {
        val dialog = DispatchDialog(project, defaultModel = "sonnet", worktree = true, summary = "Notes.txt")
        try {
            assertEquals("sonnet", dialog.modelField.text)
            assertTrue(dialog.worktreeBox.isSelected)
            assertEquals("Isolate in a git worktree", dialog.worktreeBox.text)
            assertNotNull("an instruction is required", dialog.instructionError())

            dialog.instructionArea.text = "  fix the crash \n"
            dialog.modelField.text = "  "
            dialog.worktreeBox.isSelected = false
            assertNull(dialog.instructionError())
            assertEquals(DispatchInput(instruction = "fix the crash", model = null, worktree = false), dialog.input())

            dialog.instructionArea.text = "x".repeat(ContextCollector.MAX_SELECTION_CHARS + 1)
            assertNotNull("too long for one request", dialog.instructionError())
        } finally {
            Disposer.dispose(dialog.disposable)
        }

        val off = DispatchDialog(project, defaultModel = "", worktree = false, summary = "")
        try {
            assertEquals("", off.modelField.text)
            assertFalse(off.worktreeBox.isSelected)
        } finally {
            Disposer.dispose(off.disposable)
        }
    }

    fun test_context_summary() {
        val ctx = DispatchContext(
            branch = "main",
            diagnostics = listOf(
                Diagnostic(line = 1, message = "a", severity = "error"),
                Diagnostic(line = 2, message = "b", severity = "warning"),
                Diagnostic(line = 3, message = "c", severity = "warning"),
            ),
            file = "app/src/Main.kt",
            selection = Selection(endLine = 5, startLine = 3, text = "x"),
        )
        assertEquals("app/src/Main.kt · lines 3–5 · 1 error, 2 warnings · branch main", contextSummary(ctx))
        assertEquals("Main.kt · line 3", contextSummary(DispatchContext(file = "Main.kt", selection = Selection(3, 3, "x"))))
        assertEquals("No file", contextSummary(DispatchContext()))
    }

    private val params = DispatchParams(
        context = DispatchContext(file = "Main.kt", diagnostics = emptyList()),
        cwd = "/p/app",
        model = "sonnet",
        prompt = "fix it",
        worktree = true,
    )

    fun test_dispatch_not_a_repo_offers_retry_without_worktree() = runBlocking {
        val sent = mutableListOf<DispatchParams>()
        var asked = 0
        val flow = DispatchFlow(
            call = { p ->
                sent += p
                if (p.worktree == true) throw RpcException(DispatchFlow.NOT_A_REPO, "not a git repository: /p/app", null)
                DispatchResult(agentId = "ag_2", taskId = "t_2")
            },
            askRunWithoutWorktree = { asked++; true },
        )

        val result = flow.dispatch(params)

        assertEquals(DispatchResult(agentId = "ag_2", taskId = "t_2"), result)
        assertEquals(1, asked)
        assertEquals(listOf(params, params.copy(worktree = false)), sent)
    }

    fun test_dispatch_not_a_repo_declined_sends_nothing_more() = runBlocking {
        val sent = mutableListOf<DispatchParams>()
        val flow = DispatchFlow(
            call = { p -> sent += p; throw RpcException(DispatchFlow.NOT_A_REPO, "not a git repository", null) },
            askRunWithoutWorktree = { false },
        )

        assertNull(flow.dispatch(params))
        assertEquals(listOf(params), sent)
    }

    fun test_dispatch_other_errors_are_not_retried() = runBlocking {
        var asked = false
        val flow = DispatchFlow(
            call = { throw RpcException(-32006, "invalid cwd", null) },
            askRunWithoutWorktree = { asked = true; true },
        )

        val e = runCatching { flow.dispatch(params) }.exceptionOrNull()
        assertEquals(-32006, (e as RpcException).code)
        assertFalse(asked)
    }

    private companion object {
        val FINISHED = setOf(AgentState.Completed, AgentState.Failed, AgentState.Killed, AgentState.Ended)
    }
}
