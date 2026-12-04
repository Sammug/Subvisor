package dev.helm.jetbrains.toolwindow

import dev.helm.jetbrains.rpc.RpcException
import dev.helm.jetbrains.toolwindow.AgentActions.Action
import dev.helm.protocol.AgentOrigin
import dev.helm.protocol.AgentState
import dev.helm.protocol.AgentSummary
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.add
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AgentActionsTest {
    private fun agent(
        origin: AgentOrigin,
        state: AgentState,
        hasPid: Boolean = false,
        worktreePath: String? = null,
    ) = AgentSummary(
        agentId = "ag_1",
        cwd = "/p",
        hasPid = hasPid,
        lastActivity = "2026-12-04T10:00:00Z",
        origin = origin,
        pendingApprovals = 0,
        queuedMessages = 0,
        state = state,
        title = "t",
        worktreePath = worktreePath,
    )

    private fun helm(state: AgentState, worktreePath: String? = null) = agent(AgentOrigin.Helm, state, worktreePath = worktreePath)
    private fun term(state: AgentState, hasPid: Boolean = true) = agent(AgentOrigin.Terminal, state, hasPid)

    private val live = listOf(AgentState.Created, AgentState.Running, AgentState.AwaitingApproval, AgentState.Idle, AgentState.Paused)
    private val terminal = listOf(AgentState.Completed, AgentState.Failed, AgentState.Killed, AgentState.Ended)

    @Test
    fun actions_matrix() {
        // Send: any non-terminal agent.
        for (s in live) {
            assertTrue("helm $s", Action.Send in AgentActions.available(helm(s)))
            assertTrue("term $s", Action.Send in AgentActions.available(term(s)))
        }
        for (s in terminal) {
            assertFalse("helm $s", Action.Send in AgentActions.available(helm(s)))
            assertFalse("term $s", Action.Send in AgentActions.available(term(s)))
        }

        // Stop: Helm-run in running|awaitingApproval|idle.
        for (s in AgentState.entries) {
            val expected = s in setOf(AgentState.Running, AgentState.AwaitingApproval, AgentState.Idle)
            assertEquals("helm stop $s", expected, Action.Stop in AgentActions.available(helm(s)))
        }
        // Stop: terminal in running|awaitingApproval with hasPid.
        for (s in AgentState.entries) {
            val expected = s in setOf(AgentState.Running, AgentState.AwaitingApproval)
            assertEquals("term stop $s", expected, Action.Stop in AgentActions.available(term(s)))
            assertFalse("term stop $s without pid", Action.Stop in AgentActions.available(term(s, hasPid = false)))
        }

        // EndSession, TakeOver: terminal, not ended, with hasPid.
        for (s in AgentState.entries) {
            val expected = s !in terminal
            assertEquals("term end $s", expected, Action.EndSession in AgentActions.available(term(s)))
            assertEquals("term takeOver $s", expected, Action.TakeOver in AgentActions.available(term(s)))
            assertFalse("term end $s without pid", Action.EndSession in AgentActions.available(term(s, hasPid = false)))
            assertFalse("term takeOver $s without pid", Action.TakeOver in AgentActions.available(term(s, hasPid = false)))
            assertFalse("helm end $s", Action.EndSession in AgentActions.available(helm(s)))
            assertFalse("helm takeOver $s", Action.TakeOver in AgentActions.available(helm(s)))
        }

        // Done: Helm-run in idle.
        for (s in AgentState.entries) {
            assertEquals("helm done $s", s == AgentState.Idle, Action.Done in AgentActions.available(helm(s)))
            assertFalse("term done $s", Action.Done in AgentActions.available(term(s)))
        }

        // RemoveWorktree: Helm-run, terminal state, worktreePath != null.
        for (s in AgentState.entries) {
            val expected = s in terminal
            assertEquals("helm rm $s", expected, Action.RemoveWorktree in AgentActions.available(helm(s, worktreePath = "/w")))
            assertFalse("helm rm $s no worktree", Action.RemoveWorktree in AgentActions.available(helm(s)))
            assertFalse(
                "term rm $s",
                Action.RemoveWorktree in AgentActions.available(agent(AgentOrigin.Terminal, s, true, "/w")),
            )
        }
    }

    @Test
    fun stop_label_depends_on_origin() {
        // Buttons in title case (IntelliJ UI guidelines), like End Session… and Take Over….
        assertEquals("Stop (Kill)", AgentActions.stopLabel(helm(AgentState.Running)))
        assertEquals("Stop at Next Tool Call", AgentActions.stopLabel(term(AgentState.Running)))
    }

    /** While (re)connecting the daemon may well be running: say what is true. */
    @Test
    fun not_connected_copy() {
        assertEquals("Not connected to Helm", AgentActions.describe(dev.helm.jetbrains.rpc.NotConnected()))
    }

    @Test
    fun worktree_error_changed_files() {
        val e = RpcException(-32012, "dirty", buildJsonObject { putJsonArray("changedFiles") { add("a.kt"); add("b.kt") } })
        assertEquals(listOf("a.kt", "b.kt"), AgentActions.changedFiles(e))
        assertNull(AgentActions.changedFiles(RpcException(-32012, "git failed", null)))
        assertNull(AgentActions.changedFiles(RpcException(-32002, "x", null)))
    }

    @Test
    fun takeover_failed_resume_command() {
        val e = RpcException(-32011, "failed", buildJsonObject { put("sessionId", "s-1"); put("cwd", "/a b/it's") })
        assertEquals("cd '/a b/it'\\''s' && claude --resume s-1", AgentActions.resumeCommand(e))
        assertNull(AgentActions.resumeCommand(RpcException(-32011, "failed", null)))
    }
}
