package dev.subvisor.jetbrains.approvals

import dev.subvisor.protocol.Event
import dev.subvisor.protocol.EventKind
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import java.nio.file.Path

class EditTrackerTest {
    private var seq = 0L

    private fun ev(kind: EventKind, payload: JsonObject, agentId: String = "ag_1") = Event(
        agentId = agentId,
        kind = kind,
        payload = payload,
        provider = "claude-code",
        seq = ++seq,
        ts = "2026-12-04T10:00:00Z",
        v = 1,
    )

    private fun requested(id: String, tool: String, key: String, path: String) = ev(EventKind.ToolCallRequested, buildJsonObject {
        put("callId", id)
        put("tool", tool)
        putJsonObject("args") { put(key, path) }
        put("risk", "high")
    })

    private fun completed(id: String, tool: String) = ev(EventKind.ToolCallCompleted, buildJsonObject {
        put("callId", id)
        put("tool", tool)
        put("ok", true)
        put("output", "")
    })

    @Test
    fun edit_tool_completion_refreshes_its_file() {
        val t = EditTracker()
        val cwd = { _: String -> "/work/app" }
        assertNull(t.onEvent(requested("c1", "Edit", "file_path", "/work/app/A.kt"), cwd))
        assertNull(t.onEvent(requested("c2", "Read", "file_path", "/work/app/B.kt"), cwd))
        assertNull(t.onEvent(requested("c3", "Write", "file_path", "src/C.kt"), cwd))
        assertNull(t.onEvent(requested("c4", "NotebookEdit", "notebook_path", "/work/app/n.ipynb"), cwd))

        assertEquals(Path.of("/work/app/A.kt"), t.onEvent(completed("c1", "Edit"), cwd))
        assertNull("not an edit tool", t.onEvent(completed("c2", "Read"), cwd))
        assertEquals("relative to the agent's cwd", Path.of("/work/app/src/C.kt"), t.onEvent(completed("c3", "Write"), cwd))
        assertEquals(Path.of("/work/app/n.ipynb"), t.onEvent(completed("c4", "NotebookEdit"), cwd))
        assertNull("once per call", t.onEvent(completed("c1", "Edit"), cwd))

        // Denied: forgotten.
        t.onEvent(requested("c5", "MultiEdit", "file_path", "/work/app/D.kt"), cwd)
        t.onEvent(ev(EventKind.ToolCallDenied, buildJsonObject { put("callId", "c5") }), cwd)
        assertNull(t.onEvent(completed("c5", "MultiEdit"), cwd))
    }
}
