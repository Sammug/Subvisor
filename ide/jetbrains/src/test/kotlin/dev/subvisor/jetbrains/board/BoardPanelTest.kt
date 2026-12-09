package dev.subvisor.jetbrains.board

import com.intellij.openapi.components.service
import com.intellij.openapi.util.Disposer
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import dev.subvisor.jetbrains.rpc.ConnState
import dev.subvisor.jetbrains.toolwindow.AgentOverrides
import dev.subvisor.jetbrains.toolwindow.AgentVisibility
import dev.subvisor.jetbrains.toolwindow.buildTree
import dev.subvisor.protocol.AgentKind
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.AgentSummary
import dev.subvisor.protocol.UnconnectedSession
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import java.time.Instant

/** The board's sections and card reuse, rendered directly (the collectors aren't started). */
class BoardPanelTest : BasePlatformTestCase() {
    private val now = Instant.parse("2026-12-08T10:10:00Z")
    private lateinit var scope: CoroutineScope
    private lateinit var panel: BoardPanel

    override fun setUp() {
        super.setUp()
        scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        panel = BoardPanel(project, scope)
    }

    override fun tearDown() {
        try {
            Disposer.dispose(panel)
            scope.cancel()
        } finally {
            super.tearDown()
        }
    }

    private fun agent(
        id: String,
        parent: String? = null,
        state: AgentState = AgentState.Running,
        title: String = id,
        model: String? = null,
        origin: AgentOrigin = AgentOrigin.Terminal,
    ) = AgentSummary(
        agentId = id, cwd = "/work/app", hasPid = false, kind = if (parent != null) AgentKind.Subagent else AgentKind.Session,
        lastActivity = "2026-12-08T10:00:00Z", model = model, origin = origin, parentAgentId = parent, pendingApprovals = 0,
        queuedMessages = 0, startedAt = "2026-12-08T09:58:00Z", state = state, title = title,
    )

    private fun view(vararg a: AgentSummary, unconnected: List<UnconnectedSession> = emptyList(), connected: Boolean = true) =
        BoardView(buildTree(a.toList()) { true }, unconnected, connected, now, a.size)

    fun testBoard_sections_follow_tree() {
        val v = view(
            agent("s1", title = "Bug hunt", model = "Opus"),
            agent("a", "s1", title = "App module"),
            agent("b", "s1", title = "POS UI"),
            agent("c", "a", title = "Nested check"),
            agent("s2", title = "Other", origin = AgentOrigin.Subvisor, state = AgentState.Idle),
        )
        val sections = boardSections(v.nodes)
        assertEquals(listOf("s1", "s2"), sections.map { it.root.agentId })
        // Descendants are cards in the root's section, a nested one with its parent's description.
        assertEquals(listOf("a", "c", "b"), sections[0].cards.map { it.agent.agentId })
        assertEquals(listOf(null, "App module", null), sections[0].cards.map { it.parentTitle })
        assertTrue(sections[1].cards.isEmpty())

        panel.render(v)
        assertEquals(listOf("s1", "s2"), panel.sectionIds())
        assertEquals("Bug hunt", panel.sectionTitle("s1"))
        assertEquals("(Terminal, Opus)", panel.sectionMeta("s1"))
        assertEquals("(Subvisor)", panel.sectionMeta("s2"))
        assertEquals(listOf("a", "c", "b"), panel.cardIds("s1"))
    }

    fun testFinished_section_collapses() {
        panel.render(
            view(
                agent("s1", state = AgentState.Completed), agent("a", "s1", state = AgentState.Completed),
                agent("s2", state = AgentState.Idle), agent("b", "s2", state = AgentState.Running),
                // Finished itself, but a subagent still runs.
                agent("s3", state = AgentState.Ended), agent("c", "s3", state = AgentState.Running),
            ),
        )
        assertFalse(panel.isExpanded("s1"))
        assertTrue(panel.isExpanded("s2"))
        assertTrue(panel.isExpanded("s3"))
        panel.toggle("s1")
        assertTrue(panel.isExpanded("s1"))
        // The developer's choice survives a refresh.
        panel.render(
            view(
                agent("s1", state = AgentState.Completed), agent("a", "s1", state = AgentState.Completed),
                agent("s2", state = AgentState.Idle), agent("b", "s2", state = AgentState.Running),
            ),
        )
        assertTrue(panel.isExpanded("s1"))
        panel.toggle("s2")
        assertFalse(panel.isExpanded("s2"))
    }

    fun testCard_reused_across_updates() {
        panel.render(view(agent("s1"), agent("a", "s1", title = "first")))
        val card = panel.card("a")!!
        panel.render(view(agent("s1"), agent("a", "s1", state = AgentState.Paused, title = "renamed"), agent("b", "s1")))
        assertSame(card, panel.card("a"))
        assertEquals("renamed", card.title)
        assertEquals(listOf("a", "b"), panel.cardIds("s1"))
        // Gone agents drop their card.
        panel.render(view(agent("s1"), agent("b", "s1")))
        assertNull(panel.card("a"))
        assertEquals(listOf("b"), panel.cardIds("s1"))
    }

    fun testUnconnected_sessions_listed_at_the_bottom() {
        val u = UnconnectedSession(cwd = "/work/zed", pid = 7, startedAt = "2026-12-01T09:00:00Z")
        panel.render(view(agent("s1"), unconnected = listOf(u)))
        assertEquals(listOf("claude in /work/zed"), panel.unconnectedTexts())
        assertEquals("Not connected — restart this session to include it", panel.unconnectedHint())
    }

    fun testCards_wrap_at_a_minimum_width() {
        panel.render(view(agent("s1"), agent("a", "s1"), agent("b", "s1"), agent("c", "s1")))
        val grid = panel.grid("s1")
        // 900 px fits three 260 px cards; 500 px fits one.
        assertEquals(listOf(0, 0, 0), laidOut(grid, 900).map { it.y })
        assertEquals(1, laidOut(grid, 500).map { it.x }.distinct().size)
    }

    private fun laidOut(grid: javax.swing.JPanel, width: Int): List<java.awt.Rectangle> {
        grid.setSize(width, 1000)
        grid.doLayout()
        return grid.components.map { it.bounds }
    }

    fun testClear_finished_in_one_view_hides_in_the_board() {
        val agents = listOf(
            agent("s1", state = AgentState.Completed), agent("a", "s1", state = AgentState.Completed),
            agent("s2", state = AgentState.Running),
        )
        fun ids(o: AgentOverrides) = boardView(agents, ConnState.Connecting, emptyList(), true, emptyList(), emptyList(), now, o)
            .nodes.map { it.agent.agentId }
        val visibility = project.service<AgentVisibility>()
        assertEquals(listOf("s2", "s1"), ids(visibility.overrides.value))
        // What the tool window's Clear Finished calls.
        visibility.clearFinished(agents)
        assertEquals(listOf("s2"), ids(visibility.overrides.value))
        // Picking an agent (Review, Take over) lists it again.
        visibility.pin("s1")
        assertEquals(listOf("s2", "s1"), ids(visibility.overrides.value))
        visibility.retain(emptySet())
        assertEquals(AgentOverrides(), visibility.overrides.value)
    }

    fun testFinished_card_result_is_asked_for_once_and_only_while_connected() {
        val done = arrayOf(agent("s1"), agent("a", "s1", state = AgentState.Completed).copy(resultAvailable = true))
        panel.render(view(*done, connected = false))
        assertEquals(0, panel.resultRequests)
        repeat(10) { panel.render(view(*done)) }
        assertEquals(1, panel.resultRequests)
    }

    /**
     * The test IDE's editor manager only opens text editors, so the tab itself can't be counted here. What makes the
     * platform reuse a tab is the same file: one [BoardFile] per project, handed to `openFile` every time.
     */
    fun testOpen_board_twice_reuses_one_tab() {
        val host = project.service<SubvisorBoardHost>()
        assertSame(host.file, project.service<SubvisorBoardHost>().file)
        assertEquals("Subvisor Board", host.file.name)
        val provider = BoardEditorProvider()
        assertTrue(provider.accept(project, host.file))
        assertFalse(provider.accept(project, myFixture.configureByText("a.txt", "x").virtualFile))
        val editor = provider.createEditor(project, host.file)
        try {
            assertSame(host.file, editor.file)
            assertEquals("Subvisor Board", editor.name)
            assertNotNull(editor.component)
        } finally {
            Disposer.dispose(editor)
        }
        assertNotNull(com.intellij.openapi.actionSystem.ActionManager.getInstance().getAction("Subvisor.OpenBoard").templatePresentation.icon)
    }
}
