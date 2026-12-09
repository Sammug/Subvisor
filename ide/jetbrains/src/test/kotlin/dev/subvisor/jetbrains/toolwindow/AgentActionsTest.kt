package dev.subvisor.jetbrains.toolwindow

import dev.subvisor.jetbrains.rpc.RpcException
import dev.subvisor.jetbrains.toolwindow.AgentActions.Action
import dev.subvisor.protocol.AgentKind
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.AgentSummary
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

    private fun subvisor(state: AgentState, worktreePath: String? = null) = agent(AgentOrigin.Subvisor, state, worktreePath = worktreePath)
    private fun term(state: AgentState, hasPid: Boolean = true) = agent(AgentOrigin.Terminal, state, hasPid)

    private val live = listOf(AgentState.Created, AgentState.Running, AgentState.AwaitingApproval, AgentState.Idle, AgentState.Paused)
    private val terminal = listOf(AgentState.Completed, AgentState.Failed, AgentState.Killed, AgentState.Ended)

    @Test
    fun actions_matrix() {
        // Send: any non-terminal agent.
        for (s in live) {
            assertTrue("subvisor $s", Action.Send in AgentActions.available(subvisor(s)))
            assertTrue("term $s", Action.Send in AgentActions.available(term(s)))
        }
        for (s in terminal) {
            assertFalse("subvisor $s", Action.Send in AgentActions.available(subvisor(s)))
            assertFalse("term $s", Action.Send in AgentActions.available(term(s)))
        }

        // Stop: Subvisor-run in running|awaitingApproval|idle.
        for (s in AgentState.entries) {
            val expected = s in setOf(AgentState.Running, AgentState.AwaitingApproval, AgentState.Idle)
            assertEquals("subvisor stop $s", expected, Action.Stop in AgentActions.available(subvisor(s)))
        }
        // Stop: terminal in running|awaitingApproval|paused (a soft stop through hooks: no pid needed; a paused main
        // thread, held by Pause All, has its held call denied).
        for (s in AgentState.entries) {
            val expected = s in setOf(AgentState.Running, AgentState.AwaitingApproval, AgentState.Paused)
            assertEquals("term stop $s", expected, Action.Stop in AgentActions.available(term(s)))
            assertEquals("term stop $s without pid", expected, Action.Stop in AgentActions.available(term(s, hasPid = false)))
        }

        // EndSession, TakeOver: terminal, not ended, with hasPid.
        for (s in AgentState.entries) {
            val expected = s !in terminal
            assertEquals("term end $s", expected, Action.EndSession in AgentActions.available(term(s)))
            assertEquals("term takeOver $s", expected, Action.TakeOver in AgentActions.available(term(s)))
            assertFalse("term end $s without pid", Action.EndSession in AgentActions.available(term(s, hasPid = false)))
            assertFalse("term takeOver $s without pid", Action.TakeOver in AgentActions.available(term(s, hasPid = false)))
            assertFalse("subvisor end $s", Action.EndSession in AgentActions.available(subvisor(s)))
            assertFalse("subvisor takeOver $s", Action.TakeOver in AgentActions.available(subvisor(s)))
        }

        // Done: Subvisor-run in idle.
        for (s in AgentState.entries) {
            assertEquals("subvisor done $s", s == AgentState.Idle, Action.Done in AgentActions.available(subvisor(s)))
            assertFalse("term done $s", Action.Done in AgentActions.available(term(s)))
        }

        // RemoveWorktree: Subvisor-run, terminal state, worktreePath != null.
        for (s in AgentState.entries) {
            val expected = s in terminal
            assertEquals("subvisor rm $s", expected, Action.RemoveWorktree in AgentActions.available(subvisor(s, worktreePath = "/w")))
            assertFalse("subvisor rm $s no worktree", Action.RemoveWorktree in AgentActions.available(subvisor(s)))
            assertFalse(
                "term rm $s",
                Action.RemoveWorktree in AgentActions.available(agent(AgentOrigin.Terminal, s, true, "/w")),
            )
        }
    }

    /** Spec §5.3, ruling R18: while background subagents run, *Done* says the finish waits for them. */
    @Test
    fun done_label_while_subagents_run() {
        fun label(a: AgentSummary) = dev.subvisor.jetbrains.SubvisorBundle.message(AgentActions.doneLabelKey(a))
        assertEquals("Done", label(subvisor(AgentState.Idle)))
        assertEquals("Done", label(subvisor(AgentState.Idle).copy(runningSubagents = 0)))
        assertEquals("Done when subagents finish", label(subvisor(AgentState.Idle).copy(runningSubagents = 2)))
        assertTrue(Action.Done in AgentActions.available(subvisor(AgentState.Idle).copy(runningSubagents = 2)))
    }

    @Test
    fun stop_label_depends_on_origin() {
        // Buttons in title case (IntelliJ UI guidelines), like End Session… and Take Over….
        assertEquals("Stop (Kill)", AgentActions.stopLabel(subvisor(AgentState.Running)))
        assertEquals("Stop at Next Tool Call", AgentActions.stopLabel(term(AgentState.Running)))
    }

    /** While (re)connecting the daemon may well be running: say what is true. */
    @Test
    fun not_connected_copy() {
        assertEquals("Not connected to Subvisor", AgentActions.describe(dev.subvisor.jetbrains.rpc.NotConnected()))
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

    private fun sub(
        state: AgentState,
        pausing: Boolean? = null,
        result: Boolean? = null,
        origin: AgentOrigin = AgentOrigin.Terminal,
    ) = agent(origin, state).copy(kind = AgentKind.Subagent, parentAgentId = "ag_p", pausing = pausing, resultAvailable = result)

    private fun session(state: AgentState, pausing: Boolean? = null) = agent(AgentOrigin.Terminal, state).copy(kind = AgentKind.Session, pausing = pausing)

    /** The table of spec 5.7: what a subagent row offers by state. */
    @Test
    fun subagent_actions_by_state() {
        class Row(val s: AgentSummary, val expected: Set<Action>)
        val rows = listOf(
            Row(sub(AgentState.Running), setOf(Action.Pause, Action.Stop)),
            Row(sub(AgentState.Running, pausing = true), setOf(Action.Resume, Action.Stop)),
            Row(sub(AgentState.Paused), setOf(Action.Resume, Action.Stop)),
            Row(sub(AgentState.AwaitingApproval), setOf(Action.Pause, Action.Stop)),
            Row(sub(AgentState.Completed, result = true), setOf(Action.ViewResult)),
            Row(sub(AgentState.Completed), emptySet()),
            Row(sub(AgentState.Failed, result = true), setOf(Action.ViewResult)),
            Row(sub(AgentState.Running, result = true), setOf(Action.Pause, Action.Stop, Action.ViewResult)),
            Row(sub(AgentState.Paused, result = true), setOf(Action.Resume, Action.Stop, Action.ViewResult)),
            // A Subvisor-run session's subagent inherits its origin but is controlled as a subagent.
            Row(sub(AgentState.Running, origin = AgentOrigin.Subvisor), setOf(Action.Pause, Action.Stop)),
        )
        for (r in rows) {
            assertEquals("${r.s.state} pausing=${r.s.pausing} result=${r.s.resultAvailable} ${r.s.origin}", r.expected, AgentActions.available(r.s))
        }
        val never = setOf(Action.Send, Action.EndSession, Action.TakeOver, Action.Done, Action.RemoveWorktree, Action.PauseAll, Action.ResumeAll)
        for (s in AgentState.entries) {
            for (origin in AgentOrigin.entries) {
                assertTrue("$s $origin", AgentActions.available(sub(s, origin = origin, result = true)).none { it in never })
            }
        }
    }

    @Test
    fun session_never_gets_view_result() {
        for (s in AgentState.entries) {
            val kids = listOf(sub(AgentState.Running, result = true))
            assertFalse("$s", Action.ViewResult in AgentActions.available(session(s).copy(resultAvailable = true), kids))
            assertFalse("$s subvisor", Action.ViewResult in AgentActions.available(subvisor(s).copy(resultAvailable = true)))
        }
    }

    @Test
    fun session_pause_all_and_resume_all() {
        val running = sub(AgentState.Running)
        val paused = sub(AgentState.Paused)
        val pausing = sub(AgentState.Running, pausing = true)
        val done = sub(AgentState.Completed)
        fun acts(s: AgentSummary, vararg kids: AgentSummary) = AgentActions.available(s, kids.toList()).filter { it == Action.PauseAll || it == Action.ResumeAll }.toSet()
        assertEquals(setOf(Action.PauseAll), acts(session(AgentState.Idle), running))
        assertEquals(setOf(Action.PauseAll), acts(session(AgentState.Running), running, done))
        assertEquals(setOf(Action.ResumeAll), acts(session(AgentState.Idle), running, paused))
        assertEquals(setOf(Action.ResumeAll), acts(session(AgentState.Idle), pausing))
        assertEquals(setOf(Action.ResumeAll), acts(session(AgentState.Paused)))
        // A held main thread with no live subagents: Resume All, and Stop too (the daemon denies the held call).
        assertTrue(Action.Stop in AgentActions.available(session(AgentState.Paused), listOf(done)))
        assertEquals(setOf(Action.ResumeAll), acts(session(AgentState.Running, pausing = true)))
        // Nothing left to pause.
        assertEquals(emptySet<Action>(), acts(session(AgentState.Idle), done))
        assertEquals(emptySet<Action>(), acts(session(AgentState.Idle)))
        assertEquals(emptySet<Action>(), acts(session(AgentState.Completed), done))
        // M1's session actions are unchanged by the children.
        assertTrue(Action.Send in AgentActions.available(session(AgentState.Idle), listOf(running)))
    }

    @Test
    fun subagent_errors_and_stop_label() {
        assertEquals("Not supported for this kind of agent", AgentActions.describe(RpcException(-32016, "x", null)))
        assertEquals("This subagent has no result yet", AgentActions.describe(RpcException(-32017, "x", null)))
        assertEquals("Stop at Next Tool Call", AgentActions.stopLabel(sub(AgentState.Running, origin = AgentOrigin.Subvisor)))
        assertFalse(AgentActions.stopKills(sub(AgentState.Running, origin = AgentOrigin.Subvisor)))
        assertTrue(AgentActions.stopKills(subvisor(AgentState.Running)))
    }

    @Test
    fun idle_terminal_session_with_running_subagents_can_be_stopped() {
        val running = sub(AgentState.Running)
        val done = sub(AgentState.Completed)
        val idle = agent(AgentOrigin.Terminal, AgentState.Idle, hasPid = true)
        assertFalse(Action.Stop in AgentActions.available(idle))
        assertFalse(Action.Stop in AgentActions.available(idle, listOf(done)))
        assertTrue(Action.Stop in AgentActions.available(idle, listOf(done, running)))
        assertTrue(Action.Stop in AgentActions.available(agent(AgentOrigin.Terminal, AgentState.Idle, hasPid = false), listOf(running)))
        assertFalse(Action.Stop in AgentActions.available(agent(AgentOrigin.Terminal, AgentState.Completed, hasPid = true), listOf(done)))
    }
}
