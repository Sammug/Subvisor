package dev.subvisor.jetbrains.toolwindow

import dev.subvisor.protocol.AgentKind
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.AgentSummary
import dev.subvisor.protocol.Event
import dev.subvisor.protocol.EventKind
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Test
import java.time.Instant

class AgentDetailPanelTest {
    private val now = Instant.parse("2026-12-08T10:10:00Z")

    private fun sub(
        state: AgentState = AgentState.Running,
        pausing: Boolean? = null,
        deadline: String? = null,
        type: String? = "Explore",
        model: String? = "Opus",
        tools: Long? = 12,
    ) = AgentSummary(
        agentId = "sub_a", cwd = "/work/app", hasPid = false, kind = AgentKind.Subagent, lastActivity = "2026-12-08T10:09:00Z",
        model = model, origin = AgentOrigin.Terminal, parentAgentId = "s1", pauseDeadline = deadline, pausing = pausing,
        pendingApprovals = 0, queuedMessages = 0, startedAt = "2026-12-08T10:06:00Z", state = state, subagentType = type,
        title = "Find the callers", toolCalls = tools,
    )

    @Test
    fun subagent_header_text() {
        assertEquals(
            listOf("Find the callers", "Explore · Opus", "12 tool calls · 4m"),
            subagentHeaderLines(sub(), now),
        )
        // Missing type/model drop their line or half; one tool call is singular; null counts are zero.
        assertEquals(listOf("Find the callers", "Opus", "1 tool call · 4m"), subagentHeaderLines(sub(type = null, tools = 1), now))
        assertEquals(listOf("Find the callers", "0 tool calls · 4m"), subagentHeaderLines(sub(type = null, model = null, tools = null), now))
        assertEquals("Pausing…", subagentHeaderLines(sub(pausing = true), now).last())
        val paused = sub(AgentState.Paused, deadline = "2026-12-08T10:52:00Z")
        assertEquals("Paused · 42m left", subagentHeaderLines(paused, now).last())
    }

    @Test
    fun handback_line_label() {
        val m = OutputModel(descriptionOf = { id -> if (id == "sub_a") "Find the callers" else null })
        fun user(handback: String?) = Event(
            agentId = "s1", kind = EventKind.MessageUser, provider = "claude-code", seq = 1, ts = "2026-12-08T10:00:00Z", v = 1,
            payload = buildJsonObject {
                put("text", "<task-notification>…</task-notification>")
                if (handback != null) put("handback", handback)
            },
        )
        m.apply(user("sub_a"))
        m.apply(user("sub_gone"))
        m.apply(user(null))
        assertEquals(
            listOf(
                OutputLine.Notice("Result from Find the callers"),
                OutputLine.Notice("Result from sub_gone"),
                OutputLine.User("<task-notification>…</task-notification>"),
            ),
            m.lines,
        )
    }
}
