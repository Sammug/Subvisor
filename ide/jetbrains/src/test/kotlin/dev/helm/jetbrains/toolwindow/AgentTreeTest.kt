package dev.helm.jetbrains.toolwindow

import dev.helm.protocol.AgentKind
import dev.helm.protocol.AgentOrigin
import dev.helm.protocol.AgentState
import dev.helm.protocol.AgentSummary
import org.junit.Assert.assertEquals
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
}
