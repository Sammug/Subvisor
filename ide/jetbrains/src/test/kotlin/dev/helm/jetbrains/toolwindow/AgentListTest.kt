package dev.helm.jetbrains.toolwindow

import dev.helm.protocol.AgentOrigin
import dev.helm.protocol.AgentState
import dev.helm.protocol.AgentSummary
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant

class AgentListTest {
    private fun agent(
        id: String,
        state: AgentState,
        lastActivity: String = "2026-12-04T10:00:00Z",
        cwd: String = "/work/app",
        repoRoot: String? = null,
        pending: Long = 0,
        title: String = id,
    ) = AgentSummary(
        agentId = id,
        cwd = cwd,
        hasPid = false,
        lastActivity = lastActivity,
        origin = AgentOrigin.Helm,
        pendingApprovals = pending,
        queuedMessages = 0,
        repoRoot = repoRoot,
        state = state,
        title = title,
    )

    @Test
    fun sort_approval_then_running_then_idle_then_recent() {
        val sorted = sortAgents(
            listOf(
                agent("done_new", AgentState.Completed, "2026-12-04T10:09:00Z"),
                agent("idle", AgentState.Idle, "2026-12-04T10:08:00Z"),
                agent("run_old", AgentState.Running, "2026-12-04T10:01:00Z"),
                agent("appr", AgentState.AwaitingApproval, "2026-12-04T09:00:00Z"),
                agent("run_new", AgentState.Running, "2026-12-04T10:05:00.5Z"),
                // Fractional seconds don't sort as strings: 10:05:00.5Z is after 10:05:00Z.
                agent("run_mid", AgentState.Running, "2026-12-04T10:05:00Z"),
                agent("done_old", AgentState.Completed, "2026-12-04T08:00:00Z"),
            ),
        )
        assertEquals(listOf("appr", "run_new", "run_mid", "run_old", "idle", "done_new", "done_old"), sorted.map { it.agentId })
    }

    @Test
    fun project_filter() {
        assertTrue(inProject(agent("a", AgentState.Idle, cwd = "/work/app/sub"), "/work/app"))
        assertTrue(inProject(agent("a", AgentState.Idle, cwd = "/elsewhere", repoRoot = "/work/app"), "/work/app"))
        assertFalse(inProject(agent("a", AgentState.Idle, cwd = "/work/application"), "/work/app"))
        assertFalse(inProject(agent("a", AgentState.Idle, cwd = ""), "/work/app"))

        val all = listOf(agent("in", AgentState.Idle), agent("out", AgentState.Idle, cwd = "/other"), agent("gone", AgentState.Ended))
        assertEquals(listOf("in", "gone"), visibleAgents(all, "/work/app", showAll = false, hidden = emptySet()).map { it.agentId })
        assertEquals(setOf("in", "out", "gone"), visibleAgents(all, "/work/app", showAll = true, hidden = emptySet()).map { it.agentId }.toSet())
        assertEquals(listOf("in"), visibleAgents(all, "/work/app", showAll = false, hidden = setOf("gone")).map { it.agentId })
    }

    @Test
    fun row_texts() {
        assertEquals("approval (2)", stateText(agent("a", AgentState.AwaitingApproval, pending = 2)))
        assertEquals("running", stateText(agent("a", AgentState.Running)))
        assertEquals("ag_x", displayTitle(agent("ag_x", AgentState.Running, title = "")))
        val now = Instant.parse("2026-12-04T10:00:00Z")
        assertEquals("now", relativeTime("2026-12-04T09:59:58Z", now))
        assertEquals("12s", relativeTime("2026-12-04T09:59:48Z", now))
        assertEquals("3m", relativeTime("2026-12-04T09:57:00Z", now))
        assertEquals("1h", relativeTime("2026-12-04T08:30:00Z", now))
        assertEquals("2d", relativeTime("2026-12-02T09:00:00Z", now))
        assertEquals("", relativeTime("garbage", now))
    }
}
