package dev.subvisor.jetbrains.rpc

import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.EventKind
import org.junit.Assert.assertEquals
import org.junit.Test

class LiveRefreshTest {
    /** A running subagent's tool count and current tool come from agents.list: refreshed on its tool-call events. */
    @Test
    fun subagent_tool_call_events_refresh_the_list() {
        for (k in listOf(EventKind.ToolCallRequested, EventKind.ToolCallCompleted, EventKind.ToolCallDenied)) {
            assertEquals("$k subagent", true, refreshesAgentList(k, subagent = true))
            // A session's tool calls are not shown in the tree: no extra request per tool call.
            assertEquals("$k session", false, refreshesAgentList(k, subagent = false))
        }
        assertEquals(true, refreshesAgentList(EventKind.SubagentStarted, subagent = false))
        assertEquals(true, refreshesAgentList(EventKind.PauseRequested, subagent = false))
        assertEquals(true, refreshesAgentList(EventKind.State, subagent = true))
        assertEquals(false, refreshesAgentList(EventKind.State, subagent = false))
        assertEquals(false, refreshesAgentList(EventKind.ToolCallApproved, subagent = true))
    }

    /**
     * A session's `state` event into or out of `paused` refreshes the list: its `pausing` flag and `pauseDeadline`
     * change with it (Pause All holding the main thread), or the row stays on "Pausing…".
     */
    @Test
    fun session_state_to_or_from_paused_refreshes_the_list() {
        assertEquals(true, pauseChanged(EventKind.State, AgentState.Running, AgentState.Paused))
        assertEquals(true, pauseChanged(EventKind.State, AgentState.Paused, AgentState.Running))
        assertEquals(false, pauseChanged(EventKind.State, AgentState.Running, AgentState.Idle))
        assertEquals(false, pauseChanged(EventKind.State, AgentState.Paused, AgentState.Paused))
        assertEquals(false, pauseChanged(EventKind.ToolCallRequested, AgentState.Running, AgentState.Paused))
        assertEquals(true, pauseChanged(EventKind.State, null, AgentState.Paused))
    }
}
