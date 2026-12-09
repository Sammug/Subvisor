package dev.subvisor.jetbrains.board

import com.intellij.testFramework.fixtures.BasePlatformTestCase
import dev.subvisor.protocol.AgentKind
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.AgentSummary
import java.time.Instant
import javax.swing.JButton

/** A card's text and buttons. Built on the EDT, so a platform test. */
class AgentCardTest : BasePlatformTestCase() {
    private val now = Instant.parse("2026-12-08T10:10:00Z")

    private fun sub(
        state: AgentState = AgentState.Running,
        tool: String? = "Bash grep -rn x",
        pausing: Boolean? = null,
        deadline: String? = null,
        result: Boolean? = null,
        approvals: Long = 0,
        last: String = "2026-12-08T10:09:00Z",
    ) = AgentSummary(
        agentId = "sub_a", cwd = "/work/app", hasPid = false, kind = AgentKind.Subagent, lastActivity = last,
        model = "Opus", origin = AgentOrigin.Terminal, parentAgentId = "s1", pauseDeadline = deadline, pausing = pausing,
        pendingApprovals = approvals, queuedMessages = 0, startedAt = "2026-12-08T10:06:00Z", state = state,
        title = "Bug hunt: app module", toolCalls = 23, currentTool = tool, resultAvailable = result,
    )

    fun testCard_line_running_paused_done() {
        val running = cardText(sub(), null, null, now)
        assertEquals("Bug hunt: app module", running.title)
        assertEquals("Opus · 4m · 23 tools", running.status)
        assertEquals("▸ Bash grep -rn x", running.activity)
        assertNull(running.badge)

        val paused = cardText(sub(AgentState.Paused, deadline = "2026-12-08T10:52:00Z"), null, null, now)
        assertEquals("Paused · 42m left", paused.status)
        assertEquals("▸ held before: Bash grep -rn x", paused.activity)
        assertEquals("Pausing…", cardText(sub(pausing = true), null, null, now).status)

        // Done: the elapsed time stops at its last activity, and the line is the first line of the result.
        val done = cardText(sub(AgentState.Completed, result = true), null, "\n  Found 7 issues: 2 high\nmore", now)
        assertEquals("Opus · 3m · 23 tools", done.status)
        assertEquals("Found 7 issues: 2 high", done.activity)
        assertEquals("", cardText(sub(AgentState.Completed, result = true), null, null, now).activity)

        assertEquals("⚠ 2", cardText(sub(approvals = 2), null, null, now).badge)
        assertEquals("↳ Parent task", cardText(sub(), "Parent task", null, now).parent)
        assertNull(running.parent)
    }

    fun testCard_buttons_match_actions() {
        assertEquals(listOf(CardButton.Pause, CardButton.Stop, CardButton.Open), cardButtons(sub()))
        assertEquals(listOf(CardButton.Resume, CardButton.Stop, CardButton.Open), cardButtons(sub(AgentState.Paused)))
        assertEquals(listOf(CardButton.Resume, CardButton.Stop, CardButton.Open), cardButtons(sub(pausing = true)))
        assertEquals(listOf(CardButton.Result, CardButton.Copy), cardButtons(sub(AgentState.Completed, result = true)))
        // Nothing to view yet, but its output still can be.
        assertEquals(listOf(CardButton.Open), cardButtons(sub(AgentState.Failed)))

        val clicked = mutableListOf<Pair<CardButton, String>>()
        val card = AgentCard { b, a -> clicked += b to a.agentId }
        card.update(sub(), null, null, connected = true, now = now)
        assertEquals(listOf("Pause", "Stop", "Open"), card.component.buttons().map { it.text })
        card.component.buttons().first().doClick()
        assertEquals(listOf(CardButton.Pause to "sub_a"), clicked)
        // Not connected: nothing to click.
        card.update(sub(), null, null, connected = false, now = now)
        assertTrue(card.component.buttons().none { it.isEnabled })
    }

    private fun javax.swing.JComponent.buttons(): List<JButton> {
        val out = mutableListOf<JButton>()
        fun walk(c: java.awt.Component) {
            if (c is JButton) out += c
            if (c is java.awt.Container) c.components.forEach(::walk)
        }
        walk(this)
        return out
    }
}
