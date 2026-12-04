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
        val base = listOf("/work/app")
        assertEquals(listOf("in", "gone"), visibleAgents(all, base, showAll = false, hidden = emptySet()).map { it.agentId })
        assertEquals(setOf("in", "out", "gone"), visibleAgents(all, base, showAll = true, hidden = emptySet()).map { it.agentId }.toSet())
        assertEquals(listOf("in"), visibleAgents(all, base, showAll = false, hidden = setOf("gone")).map { it.agentId })
        // The project path as opened and its canonical form (macOS /var -> /private/var) both count.
        val tmp = agent("tmp", AgentState.Idle, cwd = "/private/var/proj/src")
        assertEquals(listOf("tmp"), visibleAgents(listOf(tmp), listOf("/var/proj", "/private/var/proj"), false, emptySet()).map { it.agentId })
        assertEquals(emptyList<String>(), visibleAgents(listOf(tmp), listOf("/var/proj"), false, emptySet()).map { it.agentId })
        // No base path (default project): everything.
        assertEquals(listOf("tmp"), visibleAgents(listOf(tmp), emptyList(), false, emptySet()).map { it.agentId })
    }

    @Test
    fun empty_texts() {
        val running = dev.helm.jetbrains.rpc.ConnState.Connected(dev.helm.protocol.DaemonInfo(1, 1, "", "0"), true)
        assertEquals("No agents yet", emptyListText(running, total = 0))
        assertEquals("No agents in this project", emptyListText(running, total = 3))
        assertEquals("Connecting to Helm…", emptyListText(dev.helm.jetbrains.rpc.ConnState.Connecting, total = 0))
        assertEquals("Helm is not running", emptyListText(dev.helm.jetbrains.rpc.ConnState.Stopped, total = 0))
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
