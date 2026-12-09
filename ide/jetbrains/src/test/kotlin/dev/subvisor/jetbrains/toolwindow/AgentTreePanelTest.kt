package dev.subvisor.jetbrains.toolwindow

import dev.subvisor.protocol.AgentKind
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.AgentSummary
import dev.subvisor.protocol.UnconnectedSession
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import javax.swing.JTree
import javax.swing.tree.TreePath

/** The tree's model handling, on a plain `JTree` (headless). */
class AgentTreePanelTest {
    private fun agent(id: String, parent: String? = null, state: AgentState = AgentState.Running, title: String = id) = AgentSummary(
        agentId = id,
        cwd = "/work/app",
        hasPid = false,
        kind = if (parent != null) AgentKind.Subagent else AgentKind.Session,
        lastActivity = "2026-12-08T10:00:00Z",
        origin = AgentOrigin.Terminal,
        parentAgentId = parent,
        pendingApprovals = 0,
        queuedMessages = 0,
        state = state,
        title = title,
    )

    private fun forest(vararg a: AgentSummary) = buildTree(a.toList()) { true }
    private val view = AgentTreeView(JTree())

    private fun expanded(id: String) = view.pathOf(id)!!.let { view.tree.isExpanded(it) }

    @Test
    fun tree_keeps_expansion_on_refresh() {
        view.update(forest(agent("s1"), agent("a", "s1"), agent("s2"), agent("b", "s2")), emptyList())
        // New sessions with subagents open by default.
        assertTrue(expanded("s1"))
        assertTrue(expanded("s2"))

        view.tree.collapsePath(view.pathOf("s2"))
        // A refresh with changed content (a new subagent under each, a state change) keeps what the user chose.
        view.update(forest(agent("s1"), agent("a", "s1", AgentState.Completed), agent("c", "s1"), agent("s2"), agent("b", "s2"), agent("d", "s2")), emptyList())
        assertTrue(expanded("s1"))
        assertFalse(expanded("s2"))
        assertEquals(listOf("a", "c"), childIds("s1"))
        assertEquals(listOf("b", "d"), childIds("s2"))

        // A session that had no children when first listed opens when its first subagent arrives.
        view.update(forest(agent("s1"), agent("s3")), emptyList())
        view.update(forest(agent("s1"), agent("s3"), agent("e", "s3")), emptyList())
        assertTrue(expanded("s3"))
    }

    @Test
    fun selection_survives_refresh_and_follows_the_id() {
        view.update(forest(agent("s1"), agent("a", "s1")), emptyList())
        view.tree.selectionPath = view.pathOf("a")
        assertEquals("a", view.selectedAgentId())
        view.update(forest(agent("s1"), agent("a", "s1", AgentState.Paused)), emptyList())
        assertEquals("a", view.selectedAgentId())
        view.update(forest(agent("s1")), emptyList())
        assertNull(view.selectedAgentId())
    }

    @Test
    fun unconnected_rows_have_no_actions() {
        val u = UnconnectedSession(cwd = "/work/app", pid = 7, startedAt = "2026-12-08T09:00:00Z")
        view.update(forest(agent("s1")), listOf(u))
        val rows = view.rows()
        assertEquals(listOf<Class<*>>(AgentRow::class.java, UnconnectedRow::class.java), rows.map { it.javaClass })
        assertEquals(emptySet<AgentActions.Action>(), rows.last().actions())
        // Not selectable, and so nothing for the toolbar to act on.
        val path = TreePath(view.unconnectedNodes().single().path)
        view.tree.selectionPath = path
        assertTrue(view.tree.isSelectionEmpty)
        assertNull(view.selectedAgentId())
        view.tree.selectionPath = view.pathOf("s1")
        view.tree.selectionPath = path
        assertEquals("s1", view.selectedAgentId())
    }

    @Test
    fun menu_target_row_is_identified() {
        view.update(forest(agent("s1")), listOf(UnconnectedSession(cwd = "/work/app", pid = 7, startedAt = "2026-12-08T09:00:00Z")))
        view.tree.selectionPath = view.pathOf("s1")
        // The popup asks which row is under the pointer: a greyed one gets no menu (selection stays the agent's).
        assertTrue(view.rowAt(0) is AgentRow)
        assertTrue(view.rowAt(1) is UnconnectedRow)
        assertNull(view.rowAt(5))
    }

    @Test
    fun agent_row_actions_come_from_the_node() {
        val running = agent("a", "s1")
        view.update(forest(agent("s1", state = AgentState.Idle), running), emptyList())
        val (session, sub) = view.rows().filterIsInstance<AgentRow>().let { it[0] to it[1] }
        assertTrue(AgentActions.Action.PauseAll in session.actions())
        assertTrue(AgentActions.Action.Pause in sub.actions())
        assertFalse(AgentActions.Action.PauseAll in sub.actions())
    }

    private fun childIds(id: String): List<String> =
        view.nodeOf(id)!!.children().toList().map { ((it as javax.swing.tree.DefaultMutableTreeNode).userObject as AgentRow).node.agent.agentId }
}
