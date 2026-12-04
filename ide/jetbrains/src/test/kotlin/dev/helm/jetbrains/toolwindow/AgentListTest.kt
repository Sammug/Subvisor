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

    /**
     * A worktree agent of a project in a subdirectory of its repository runs under `<repo>/.helm/worktrees/…`, outside
     * the project directory: it belongs to the project when its `repoRoot` is the project's repository root.
     */
    @Test
    fun worktree_agent_of_a_subdirectory_project_is_listed_by_repo_root() {
        val wt = agent("wt", AgentState.Running, cwd = "/work/.helm/worktrees/wt/app", repoRoot = "/work")
        val other = agent("other", AgentState.Running, cwd = "/other/.helm/worktrees/x/app", repoRoot = "/other")
        val base = listOf("/work/app")
        assertEquals(emptyList<String>(), visibleAgents(listOf(wt, other), base, false, emptySet()).map { it.agentId })
        assertEquals(listOf("wt"), visibleAgents(listOf(wt, other), base, false, emptySet(), repoRoots = listOf("/work")).map { it.agentId })
        // Same path, spelled differently (trailing separator, `..`).
        assertEquals(listOf("wt"), visibleAgents(listOf(wt), base, false, emptySet(), repoRoots = listOf("/work/app/..")).map { it.agentId })
        assertTrue(inThisProject(wt, base, listOf("/work")))
        assertFalse(inThisProject(other, base, listOf("/work")))
    }

    /** An agent asking for approval, or one picked by Review / Send to Helm, is listed whatever the project filter. */
    @Test
    fun agents_with_approvals_and_selected_agents_ignore_the_filter() {
        val asking = agent("asking", AgentState.AwaitingApproval, cwd = "/other", pending = 1)
        val picked = agent("picked", AgentState.Completed, cwd = "/other")
        val out = agent("out", AgentState.Running, cwd = "/other")
        val base = listOf("/work/app")
        assertEquals(listOf("asking"), visibleAgents(listOf(asking, picked, out), base, false, emptySet()).map { it.agentId })
        assertEquals(
            listOf("asking", "picked"),
            visibleAgents(listOf(asking, picked, out), base, false, emptySet(), pinned = setOf("picked")).map { it.agentId },
        )
        // "Clear Finished" hides a picked agent too (select() un-hides it again, by removing it from `hidden`).
        assertEquals(
            emptyList<String>(),
            visibleAgents(listOf(picked), base, false, hidden = setOf("picked"), pinned = setOf("picked")).map { it.agentId },
        )
        assertFalse(inThisProject(asking, base, emptyList()))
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
