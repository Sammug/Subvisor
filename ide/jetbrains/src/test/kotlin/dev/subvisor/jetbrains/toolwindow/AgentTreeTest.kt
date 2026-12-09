package dev.subvisor.jetbrains.toolwindow

import dev.subvisor.jetbrains.rpc.ConnState
import dev.subvisor.protocol.AgentKind
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.AgentSummary
import dev.subvisor.protocol.UnconnectedSession
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.assertNull
import org.junit.Test
import java.time.Instant

class AgentTreeTest {
    private fun agent(
        id: String,
        state: AgentState = AgentState.Running,
        parent: String? = null,
        started: String? = null,
        cwd: String = "/work/app",
        lastActivity: String = "2026-12-08T10:00:00Z",
        pauseDeadline: String? = null,
        pausing: Boolean? = null,
    ) = AgentSummary(
        agentId = id,
        cwd = cwd,
        hasPid = false,
        kind = if (parent != null) AgentKind.Subagent else AgentKind.Session,
        lastActivity = lastActivity,
        origin = AgentOrigin.Terminal,
        parentAgentId = parent,
        pauseDeadline = pauseDeadline,
        pausing = pausing,
        pendingApprovals = 0,
        queuedMessages = 0,
        startedAt = started,
        state = state,
        title = id,
    )

    private fun ids(nodes: List<AgentNode>): List<String> = nodes.map { it.agent.agentId }

    @Test
    fun tree_groups_subagents_under_session() {
        val tree = buildTree(listOf(agent("s1"), agent("sub_a", parent = "s1"), agent("s2")), visible = { true })
        assertEquals(setOf("s1", "s2"), ids(tree).toSet())
        assertEquals(listOf("sub_a"), ids(tree.first { it.agent.agentId == "s1" }.children))
        assertEquals(emptyList<String>(), ids(tree.first { it.agent.agentId == "s2" }.children))
    }

    @Test
    fun orphan_subagent_is_root() {
        val tree = buildTree(listOf(agent("sub_a", parent = "gone")), visible = { true })
        assertEquals(listOf("sub_a"), ids(tree))
    }

    @Test
    fun nested_subagent_under_its_parent() {
        val tree = buildTree(listOf(agent("s1"), agent("sub_a", parent = "s1"), agent("sub_b", parent = "sub_a")), visible = { true })
        assertEquals(listOf("s1"), ids(tree))
        val a = tree.single().children.single()
        assertEquals("sub_a", a.agent.agentId)
        assertEquals(listOf("sub_b"), ids(a.children))
        assertEquals(2 to 2, subagentCounts(tree.single()))
    }

    @Test
    fun children_ordered_by_start() {
        val tree = buildTree(
            listOf(
                agent("s1"),
                agent("sub_late", parent = "s1", started = "2026-12-08T10:05:00Z"),
                agent("sub_early", parent = "s1", started = "2026-12-08T10:01:00.5Z"),
                agent("sub_mid", parent = "s1", started = "2026-12-08T10:03:00Z"),
            ),
            visible = { true },
        )
        assertEquals(listOf("sub_early", "sub_mid", "sub_late"), ids(tree.single().children))
    }

    @Test
    fun session_visible_if_child_in_project() {
        val agents = listOf(
            agent("s1", cwd = "/elsewhere"),
            agent("sub_a", parent = "s1", cwd = "/work/app"),
            agent("s2", cwd = "/elsewhere"),
            agent("sub_b", parent = "s2", cwd = "/elsewhere"),
        )
        val tree = buildTree(agents, visible = { it.cwd == "/work/app" })
        assertEquals(listOf("s1"), ids(tree))
        assertEquals(listOf("sub_a"), ids(tree.single().children))
    }

    @Test
    fun roots_sorted_like_the_list() {
        val tree = buildTree(
            listOf(agent("idle", AgentState.Idle), agent("run", AgentState.Running), agent("appr", AgentState.AwaitingApproval)),
            visible = { true },
        )
        assertEquals(listOf("appr", "run", "idle"), ids(tree))
    }

    @Test
    fun counts_total_and_running() {
        val tree = buildTree(
            listOf(
                agent("s1"),
                agent("sub_a", parent = "s1"),
                agent("sub_b", AgentState.Completed, parent = "s1"),
                agent("sub_c", AgentState.Paused, parent = "s1"),
            ),
            visible = { true },
        )
        assertEquals(3 to 2, subagentCounts(tree.single()))
    }

    @Test
    fun waiting_text_singular_plural() {
        assertEquals("waiting on 1 subagent", waitingText(1))
        assertEquals("waiting on 3 subagents", waitingText(3))
    }

    @Test
    fun pause_left_minutes() {
        val now = Instant.parse("2026-12-08T10:00:00Z")
        val paused = agent("sub_a", AgentState.Paused, parent = "s1", pauseDeadline = "2026-12-08T10:42:10Z")
        assertEquals("Paused · 43m left", pauseLeft(paused, now))
        assertEquals("Paused · 0m left", pauseLeft(paused, Instant.parse("2026-12-08T10:50:00Z")))
        assertNull(pauseLeft(agent("sub_b", parent = "s1"), now))
        assertNull(pauseLeft(agent("sub_c", AgentState.Paused, parent = "s1"), now))
    }

    // --- Row texts ---

    private val now = Instant.parse("2026-12-08T10:00:00Z")

    private fun sub(id: String, state: AgentState = AgentState.Running, tools: Long? = 3, tool: String? = null, model: String? = "Opus", started: String? = "2026-12-08T09:56:00Z", pausing: Boolean? = null, deadline: String? = null) =
        agent(id, state, parent = "s1", started = started, pausing = pausing, pauseDeadline = deadline).copy(toolCalls = tools, currentTool = tool, model = model)

    @Test
    fun subagent_row_text() {
        assertEquals("Opus · 4m · 3 tools", subagentDetailText(sub("a"), now))
        assertEquals("Opus · Bash · 3 tools", subagentDetailText(sub("a", tool = "Bash"), now))
        assertEquals("Opus · 4m · 1 tool", subagentDetailText(sub("a", tools = 1), now))
        // The nullable fields of an older daemon.
        assertEquals("4m · 0 tools", subagentDetailText(sub("a", tools = null, model = null), now))
        assertEquals("0 tools", subagentDetailText(sub("a", tools = null, model = null, started = null), now))
        assertEquals("Opus · Pausing… · 3 tools", subagentDetailText(sub("a", pausing = true, tool = "Bash"), now))
        assertEquals(
            "Opus · Paused · 43m left · 3 tools",
            subagentDetailText(sub("a", AgentState.Paused, deadline = "2026-12-08T10:42:10Z"), now),
        )
        assertEquals("Opus · paused · 3 tools", subagentDetailText(sub("a", AgentState.Paused), now))
    }

    /** A finished subagent's elapsed time stops at its last activity, in the row, the detail header and the card. */
    @Test
    fun finished_subagent_elapsed_stops_at_last_activity() {
        val done = sub("a", AgentState.Completed).copy(lastActivity = "2026-12-08T09:58:00Z")
        val later = Instant.parse("2026-12-08T11:00:00Z")
        assertEquals("2m", elapsedText(done, later))
        assertEquals("Opus · 2m · 3 tools", subagentDetailText(done, later))
        assertEquals("3 tool calls · 2m", subagentHeaderLines(done, later)[2])
        assertEquals("Opus · 2m · 3 tools", dev.subvisor.jetbrains.board.cardText(done, null, null, later).status)
        // A running one counts on.
        assertEquals("1h", elapsedText(sub("a"), later))
    }

    @Test
    fun session_summary_text() {
        fun node(state: AgentState, vararg kids: AgentSummary) = AgentNode(agent("s1", state), kids.map { AgentNode(it, emptyList()) })
        assertNull(sessionSummaryText(node(AgentState.Running)))
        assertEquals("2 subagents (1 running)", sessionSummaryText(node(AgentState.Running, sub("a"), sub("b", AgentState.Completed))))
        assertEquals("1 subagent (0 running)", sessionSummaryText(node(AgentState.Completed, sub("a", AgentState.Completed))))
        assertEquals("waiting on 2 subagents", sessionSummaryText(node(AgentState.Idle, sub("a"), sub("b"), sub("c", AgentState.Completed))))
        assertEquals("waiting on 1 subagent", sessionSummaryText(node(AgentState.Idle, sub("a"))))
        assertEquals("waiting on 1 subagent", sessionSummaryText(node(AgentState.Idle, sub("a", AgentState.Paused))))
        assertEquals("1 subagent (0 running)", sessionSummaryText(node(AgentState.Idle, sub("a", AgentState.Completed))))
    }

    @Test
    fun state_text_shows_pausing_and_pause_left() {
        assertEquals("Pausing…", rowStateText(sub("a", pausing = true), now))
        assertEquals("Paused · 5m left", rowStateText(sub("a", AgentState.Paused, deadline = "2026-12-08T10:04:30Z"), now))
        assertEquals("running", rowStateText(sub("a"), now))
    }

    @Test
    fun unconnected_row_text_and_filter() {
        val s = UnconnectedSession(cwd = "/work/app/sub", pid = 42, startedAt = "2026-12-08T09:00:00Z")
        assertEquals("claude in /work/app/sub", unconnectedText(s))
        assertEquals("Not connected — restart this session to include it", unconnectedHint())
        assertTrue(unconnectedVisible(s, listOf("/work/app"), showAll = false))
        assertFalse(unconnectedVisible(s, listOf("/other"), showAll = false))
        assertTrue(unconnectedVisible(s, listOf("/other"), showAll = true))
        assertTrue(unconnectedVisible(s, emptyList(), showAll = false))
        assertFalse(unconnectedVisible(s.copy(cwd = "/work/application"), listOf("/work/app"), showAll = false))
    }

    // --- Moved from the flat list (M1): sorting, the project filter, texts ---

    private fun plain(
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
        origin = AgentOrigin.Subvisor,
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
                plain("done_new", AgentState.Completed, "2026-12-04T10:09:00Z"),
                plain("idle", AgentState.Idle, "2026-12-04T10:08:00Z"),
                plain("run_old", AgentState.Running, "2026-12-04T10:01:00Z"),
                plain("appr", AgentState.AwaitingApproval, "2026-12-04T09:00:00Z"),
                plain("run_new", AgentState.Running, "2026-12-04T10:05:00.5Z"),
                // Fractional seconds don't sort as strings: 10:05:00.5Z is after 10:05:00Z.
                plain("run_mid", AgentState.Running, "2026-12-04T10:05:00Z"),
                plain("done_old", AgentState.Completed, "2026-12-04T08:00:00Z"),
            ),
        )
        assertEquals(listOf("appr", "run_new", "run_mid", "run_old", "idle", "done_new", "done_old"), sorted.map { it.agentId })
    }

    @Test
    fun project_filter() {
        assertTrue(inProject(plain("a", AgentState.Idle, cwd = "/work/app/sub"), "/work/app"))
        assertTrue(inProject(plain("a", AgentState.Idle, cwd = "/elsewhere", repoRoot = "/work/app"), "/work/app"))
        assertFalse(inProject(plain("a", AgentState.Idle, cwd = "/work/application"), "/work/app"))
        assertFalse(inProject(plain("a", AgentState.Idle, cwd = ""), "/work/app"))

        val all = listOf(plain("in", AgentState.Idle), plain("out", AgentState.Idle, cwd = "/other"), plain("gone", AgentState.Ended))
        val base = listOf("/work/app")
        assertEquals(listOf("in", "gone"), visibleAgents(all, base, showAll = false, hidden = emptySet()).map { it.agentId })
        assertEquals(setOf("in", "out", "gone"), visibleAgents(all, base, showAll = true, hidden = emptySet()).map { it.agentId }.toSet())
        assertEquals(listOf("in"), visibleAgents(all, base, showAll = false, hidden = setOf("gone")).map { it.agentId })
        // The project path as opened and its canonical form (macOS /var -> /private/var) both count.
        val tmp = plain("tmp", AgentState.Idle, cwd = "/private/var/proj/src")
        assertEquals(listOf("tmp"), visibleAgents(listOf(tmp), listOf("/var/proj", "/private/var/proj"), false, emptySet()).map { it.agentId })
        assertEquals(emptyList<String>(), visibleAgents(listOf(tmp), listOf("/var/proj"), false, emptySet()).map { it.agentId })
        // No base path (default project): everything.
        assertEquals(listOf("tmp"), visibleAgents(listOf(tmp), emptyList(), false, emptySet()).map { it.agentId })
    }

    /**
     * A worktree agent of a project in a subdirectory of its repository runs under `<repo>/.subvisor/worktrees/…`, outside
     * the project directory: it belongs to the project when its `repoRoot` is the project's repository root.
     */
    @Test
    fun worktree_agent_of_a_subdirectory_project_is_listed_by_repo_root() {
        val wt = plain("wt", AgentState.Running, cwd = "/work/.subvisor/worktrees/wt/app", repoRoot = "/work")
        val other = plain("other", AgentState.Running, cwd = "/other/.subvisor/worktrees/x/app", repoRoot = "/other")
        val base = listOf("/work/app")
        assertEquals(emptyList<String>(), visibleAgents(listOf(wt, other), base, false, emptySet()).map { it.agentId })
        assertEquals(listOf("wt"), visibleAgents(listOf(wt, other), base, false, emptySet(), repoRoots = listOf("/work")).map { it.agentId })
        // Same path, spelled differently (trailing separator, `..`).
        assertEquals(listOf("wt"), visibleAgents(listOf(wt), base, false, emptySet(), repoRoots = listOf("/work/app/..")).map { it.agentId })
        assertTrue(inThisProject(wt, base, listOf("/work")))
        assertFalse(inThisProject(other, base, listOf("/work")))
    }

    /** An agent asking for approval, or one picked by Review / Send to Subvisor, is listed whatever the project filter. */
    @Test
    fun agents_with_approvals_and_selected_agents_ignore_the_filter() {
        val asking = plain("asking", AgentState.AwaitingApproval, cwd = "/other", pending = 1)
        val picked = plain("picked", AgentState.Completed, cwd = "/other")
        val out = plain("out", AgentState.Running, cwd = "/other")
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
        val running = ConnState.Connected(dev.subvisor.protocol.DaemonInfo(1, 1, "", "0"), true)
        assertEquals("No agents yet", emptyListText(running, total = 0))
        assertEquals("No agents in this project", emptyListText(running, total = 3))
        assertEquals("Connecting to Subvisor…", emptyListText(ConnState.Connecting, total = 0))
        assertEquals("Subvisor is not running", emptyListText(ConnState.Stopped, total = 0))
    }

    @Test
    fun row_texts() {
        assertEquals("approval (2)", stateText(plain("a", AgentState.AwaitingApproval, pending = 2)))
        assertEquals("running", stateText(plain("a", AgentState.Running)))
        assertEquals("ag_x", displayTitle(plain("ag_x", AgentState.Running, title = "")))
        val now = Instant.parse("2026-12-04T10:00:00Z")
        assertEquals("now", relativeTime("2026-12-04T09:59:58Z", now))
        assertEquals("12s", relativeTime("2026-12-04T09:59:48Z", now))
        assertEquals("3m", relativeTime("2026-12-04T09:57:00Z", now))
        assertEquals("1h", relativeTime("2026-12-04T08:30:00Z", now))
        assertEquals("2d", relativeTime("2026-12-02T09:00:00Z", now))
        assertEquals("", relativeTime("garbage", now))
    }
}
