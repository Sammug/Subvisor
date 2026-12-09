package dev.subvisor.jetbrains.toolwindow

import dev.subvisor.jetbrains.toolwindow.OutputLine.Notice
import dev.subvisor.jetbrains.toolwindow.OutputLine.Text
import dev.subvisor.jetbrains.toolwindow.OutputLine.Tool
import dev.subvisor.jetbrains.toolwindow.OutputLine.User
import dev.subvisor.protocol.Event
import dev.subvisor.protocol.EventKind
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class OutputModelTest {
    private var seq = 0L

    private fun ev(kind: EventKind, payload: JsonObject?, agentId: String = "ag_1") = Event(
        agentId = agentId,
        kind = kind,
        payload = payload,
        provider = "claude-code",
        seq = ++seq,
        ts = "2026-12-04T10:00:00Z",
        v = 1,
    )

    private fun delta(text: String) = ev(EventKind.MessageDelta, buildJsonObject { put("text", text) })

    private fun toolRequested(id: String, tool: String = "Read", path: String = "src/A.kt") =
        ev(EventKind.ToolCallRequested, buildJsonObject {
            put("callId", id)
            put("tool", tool)
            putJsonObject("args") { put("file_path", path) }
            put("risk", "low")
        })

    private fun toolCompleted(id: String, ok: Boolean, tool: String = "Read") =
        ev(EventKind.ToolCallCompleted, buildJsonObject {
            put("callId", id)
            put("tool", tool)
            put("ok", ok)
            put("output", "…")
        })

    @Test
    fun output_coalesces_deltas() {
        val m = OutputModel()
        listOf("Hel", "lo", " world").forEach { m.apply(delta(it)) }
        assertEquals(listOf(Text("Hello world")), m.lines)

        m.apply(toolRequested("c1"))
        m.apply(delta("Next"))
        m.apply(delta(" part"))
        assertEquals(3, m.lines.size)
        assertEquals(Text("Next part"), m.lines.last())
    }

    @Test
    fun output_tool_line_updates_on_completion() {
        val m = OutputModel()
        m.apply(toolRequested("c1", path = "src/A.kt"))
        m.apply(toolRequested("c2", tool = "Bash", path = "x"))
        assertEquals(Tool("Read", "src/A.kt", ToolStatus.Running, "c1"), m.lines[0])

        m.apply(toolCompleted("c1", ok = true))
        m.apply(toolCompleted("c2", ok = false, tool = "Bash"))
        assertEquals(2, m.lines.size)
        assertEquals(ToolStatus.Ok, (m.lines[0] as Tool).status)
        assertEquals("src/A.kt", (m.lines[0] as Tool).summary)
        assertEquals(ToolStatus.Failed, (m.lines[1] as Tool).status)

        m.apply(toolRequested("c3"))
        m.apply(ev(EventKind.ToolCallDenied, buildJsonObject {
            put("callId", "c3")
            put("tool", "Read")
            putJsonObject("args") {}
            put("risk", "low")
        }))
        assertEquals(3, m.lines.size)
        assertEquals(ToolStatus.Denied, (m.lines[2] as Tool).status)

        // A completion for a call never seen becomes its own line.
        m.apply(toolCompleted("c9", ok = true))
        assertEquals(Tool("Read", "", ToolStatus.Ok, "c9"), m.lines[3])
    }

    @Test
    fun output_user_and_notices() {
        val m = OutputModel()
        m.apply(ev(EventKind.MessageUser, buildJsonObject { put("text", "fix the crash") }))
        m.apply(ev(EventKind.MessageInjected, buildJsonObject { put("text", "also add a test") }))
        m.apply(ev(EventKind.State, buildJsonObject { put("state", "running") }))
        m.apply(ev(EventKind.ApprovalRequested, buildJsonObject {
            put("approvalId", "ap_1")
            put("agentId", "ag_1")
            put("toolName", "Edit")
            put("filePath", "src/A.kt")
            put("origin", "subvisor")
            put("requestedAt", "2026-12-04T10:00:00Z")
            putJsonObject("toolInput") {}
        }))
        m.apply(ev(EventKind.ApprovalResolved, buildJsonObject {
            put("approvalId", "ap_1")
            put("by", "client")
            put("decision", "allow")
        }))
        m.apply(ev(EventKind.SessionEnded, buildJsonObject {
            put("reason", "taken over")
            put("takenOverBy", "ag_9")
        }))
        m.apply(ev(EventKind.Usage, null))

        val l = m.lines
        assertEquals(User("fix the crash"), l[0])
        assertEquals(User("also add a test"), l[1])
        assertTrue(l.drop(2).all { it is Notice })
        assertEquals(6, l.size)
        assertTrue((l[2] as Notice).text, (l[2] as Notice).text.contains("running"))
        assertTrue((l[3] as Notice).text, (l[3] as Notice).text.contains("Edit"))
        assertTrue((l[4] as Notice).text, (l[4] as Notice).text.contains("Approved"))
        assertTrue((l[5] as Notice).text, (l[5] as Notice).text.contains("ag_9"))
    }

    @Test
    fun output_buffer_caps_lines() {
        val m = OutputModel()
        for (i in 0 until 6000) {
            m.apply(delta("chunk $i"))
            m.apply(toolRequested("c$i"))
        }
        val l = m.lines
        assertTrue("size ${l.size}", l.size <= 5000)
        assertEquals(Notice("… earlier output hidden"), l.first())
        assertEquals(1, l.count { it == OutputModel.HIDDEN })
        assertEquals(Tool("Read", "src/A.kt", ToolStatus.Running, "c5999"), l.last())

        // Completing a dropped call doesn't touch what is shown; a kept one still updates in place.
        m.apply(toolCompleted("c0", ok = true))
        m.apply(toolCompleted("c5999", ok = true))
        assertTrue(m.lines.size <= 5000)
        assertEquals(ToolStatus.Ok, (m.lines.last() as Tool).status)
        assertEquals(OutputModel.HIDDEN, m.lines.first())
    }

    @Test
    fun output_session_ended_without_reason() {
        val m = OutputModel()
        m.apply(ev(EventKind.SessionEnded, buildJsonObject { put("reason", "") }))
        m.apply(ev(EventKind.SessionEnded, buildJsonObject { put("reason", "signalled") }))
        assertEquals(listOf(Notice("Session ended"), Notice("Session ended (signalled)")), m.lines)
    }

    @Test
    fun resolved_labels_follow_origin() {
        assertEquals("Answered in terminal", resolvedLabel("hookDisconnected", "none", terminal = true))
        assertEquals("Timed out", resolvedLabel("hookDisconnected", "none", terminal = false))
        assertEquals("Timed out — answer in terminal", resolvedLabel("timedOut", "none", terminal = true))
        assertEquals("Denied", resolvedLabel("client", "deny", terminal = false))
        assertEquals("Agent stopped", resolvedLabel("agentStopped", "deny", terminal = false))
    }
}
