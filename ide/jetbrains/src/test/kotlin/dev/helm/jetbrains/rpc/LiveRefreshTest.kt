package dev.helm.jetbrains.rpc

import dev.helm.protocol.EventKind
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
}
