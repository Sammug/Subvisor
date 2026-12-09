package dev.subvisor.jetbrains.toolwindow

import com.intellij.openapi.util.Disposer
import com.intellij.openapi.wm.ToolWindowEP
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import dev.subvisor.protocol.Event
import dev.subvisor.protocol.EventKind
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject

/** The incremental document sync always shows exactly what a full render of the model would. */
class OutputViewTest : BasePlatformTestCase() {
    private var seq = 0L

    private fun ev(kind: EventKind, payload: JsonObject) = Event(
        agentId = "ag_1", kind = kind, payload = payload, provider = "claude-code", seq = ++seq,
        ts = "2026-12-04T10:00:00Z", v = 1,
    )

    private fun full(m: OutputModel) = m.lines.joinToString("") { renderLine(it) }

    fun testIncrementalSyncMatchesFullRender() {
        val view = OutputView().also { Disposer.register(testRootDisposable, it) }
        val m = OutputModel(maxLines = 40)
        for (i in 0 until 200) {
            m.apply(ev(EventKind.MessageDelta, buildJsonObject { put("text", "part $i\r\nmore") }))
            m.apply(ev(EventKind.MessageDelta, buildJsonObject { put("text", " and more\n") }))
            m.apply(ev(EventKind.ToolCallRequested, buildJsonObject {
                put("callId", "c$i")
                put("tool", "Bash")
                putJsonObject("args") { put("command", "echo $i") }
                put("risk", "low")
            }))
            // Settle a call a few lines back, so a line in the middle changes.
            if (i % 3 == 0 && i >= 3) {
                m.apply(ev(EventKind.ToolCallCompleted, buildJsonObject {
                    put("callId", "c${i - 3}")
                    put("tool", "Bash")
                    put("ok", i % 2 == 0)
                    put("output", "")
                }))
            }
            if (i % 7 == 0) m.apply(ev(EventKind.State, buildJsonObject { put("state", "idle") }))
            // Not every event gets its own redraw.
            if (i % 2 == 0) {
                view.show(m.lines, m.dropped)
                assertEquals("after $i", full(m), view.text)
            }
        }
        view.show(m.lines, m.dropped)
        assertEquals(full(m), view.text)
        assertTrue(view.text.startsWith("— … earlier output hidden\n"))

        view.clear()
        assertEquals("", view.text)
        // A fresh model after clear (another agent).
        val other = OutputModel()
        other.apply(ev(EventKind.MessageUser, buildJsonObject { put("text", "hi") }))
        view.show(other.lines, other.dropped)
        assertEquals("> hi\n", view.text)
    }

    fun testFollowsEndUntilUserScrollsUp() {
        val view = OutputView().also { Disposer.register(testRootDisposable, it) }
        val editor = view.editorForTests
        editor.component.setSize(400, 200)
        val m = OutputModel()
        fun write(n: Int) {
            repeat(n) { m.apply(ev(EventKind.MessageUser, buildJsonObject { put("text", "line ${seq}") })) }
            view.show(m.lines, m.dropped)
            editor.component.validate()
        }
        fun bottomVisible(): Boolean {
            val va = editor.scrollingModel.visibleArea
            return va.y + va.height >= editor.contentComponent.height - editor.lineHeight
        }

        write(200)
        assertTrue(view.stickToEnd)
        write(1) // re-scroll after layout caught up with the first batch
        assertTrue("visible area at the end", bottomVisible())
        assertTrue(editor.scrollingModel.verticalScrollOffset > 0)

        // The user scrolls up: no more following.
        editor.scrollingModel.disableAnimation()
        editor.scrollingModel.scrollVertically(0)
        assertFalse(view.stickToEnd)
        write(50)
        write(1)
        assertEquals(0, editor.scrollingModel.verticalScrollOffset)
        assertFalse(view.stickToEnd)

        // Back to the bottom: following again.
        editor.scrollingModel.scrollVertically(editor.contentComponent.height)
        assertTrue(view.stickToEnd)
        write(50)
        write(1)
        assertTrue(bottomVisible())

        // Another agent: follows from the start.
        editor.scrollingModel.scrollVertically(0)
        assertFalse(view.stickToEnd)
        view.clear()
        assertTrue(view.stickToEnd)
    }

    fun testToolWindowIsRegistered() {
        assertTrue(ToolWindowEP.EP_NAME.extensionList.any { it.id == "Subvisor" && it.factoryClass == SubvisorToolWindowFactory::class.java.name })
    }

    fun testPanelBuildsAndDisposes() {
        val panel = SubvisorToolWindowPanel(project)
        Disposer.register(testRootDisposable, panel)
        assertNotNull(panel.component)
    }
}
