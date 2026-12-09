package dev.subvisor.jetbrains.board

import com.intellij.icons.AllIcons
import com.intellij.openapi.Disposable
import com.intellij.openapi.application.EDT
import com.intellij.openapi.components.service
import com.intellij.openapi.ide.CopyPasteManager
import com.intellij.openapi.project.Project
import com.intellij.openapi.util.Disposer
import com.intellij.openapi.util.IconLoader
import com.intellij.ui.OnePixelSplitter
import com.intellij.ui.ScrollPaneFactory
import com.intellij.ui.components.ActionLink
import com.intellij.ui.components.JBLabel
import com.intellij.ui.components.JBPanelWithEmptyText
import com.intellij.util.ui.JBFont
import com.intellij.util.ui.JBUI
import com.intellij.util.ui.UIUtil
import dev.subvisor.jetbrains.SubvisorBundle
import dev.subvisor.jetbrains.daemon.TERMINAL_STATES
import dev.subvisor.jetbrains.rpc.ConnState
import dev.subvisor.jetbrains.rpc.SubvisorConnection
import dev.subvisor.jetbrains.rpc.call
import dev.subvisor.jetbrains.settings.SubvisorSettings
import dev.subvisor.jetbrains.toolwindow.AgentActions
import dev.subvisor.jetbrains.toolwindow.AgentActions.Action
import dev.subvisor.jetbrains.toolwindow.AgentDetailPanel
import dev.subvisor.jetbrains.toolwindow.AgentNode
import dev.subvisor.jetbrains.toolwindow.AgentOverrides
import dev.subvisor.jetbrains.toolwindow.AgentVisibility
import dev.subvisor.jetbrains.toolwindow.ProjectFilter
import dev.subvisor.jetbrains.toolwindow.buildTree
import dev.subvisor.jetbrains.toolwindow.displayTitle
import dev.subvisor.jetbrains.toolwindow.emptyListText
import dev.subvisor.jetbrains.toolwindow.hasResult
import dev.subvisor.jetbrains.toolwindow.inThisProject
import dev.subvisor.jetbrains.toolwindow.rowStateText
import dev.subvisor.jetbrains.toolwindow.runAgentAction
import dev.subvisor.jetbrains.toolwindow.sessionSummaryText
import dev.subvisor.jetbrains.toolwindow.stateIcon
import dev.subvisor.jetbrains.toolwindow.unconnectedHint
import dev.subvisor.jetbrains.toolwindow.unconnectedText
import dev.subvisor.jetbrains.toolwindow.unconnectedVisible
import dev.subvisor.jetbrains.toolwindow.visibleAgents
import dev.subvisor.protocol.AgentIdParams
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentResult
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.AgentStateResult
import dev.subvisor.protocol.AgentSummary
import dev.subvisor.protocol.UnconnectedSession
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.awt.BorderLayout
import java.awt.CardLayout
import java.awt.Component
import java.awt.Container
import java.awt.Dimension
import java.awt.FlowLayout
import java.awt.LayoutManager
import java.awt.Rectangle
import java.awt.datatransfer.StringSelection
import java.awt.event.MouseAdapter
import java.awt.event.MouseEvent
import java.time.Instant
import javax.swing.BoxLayout
import javax.swing.JButton
import javax.swing.JComponent
import javax.swing.JPanel
import javax.swing.Scrollable
import javax.swing.SwingUtilities
import kotlin.math.max
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds

/** A card's agent, and the description of its parent when that is another subagent. */
internal data class BoardCard(val agent: AgentSummary, val parentTitle: String?)

/** One session (or orphaned subagent) with the cards of its subagents, nested ones included. */
internal data class BoardSection(val root: AgentSummary, val direct: List<AgentSummary>, val cards: List<BoardCard>) {
    /** Nothing in it is running: collapsed to one line by default. */
    val finished: Boolean get() = root.state in TERMINAL_STATES && cards.all { it.agent.state in TERMINAL_STATES }
}

/** One section per root, its descendants as cards in tree order. */
internal fun boardSections(nodes: List<AgentNode>): List<BoardSection> = nodes.map { root ->
    val cards = mutableListOf<BoardCard>()
    fun walk(n: AgentNode) {
        for (c in n.children) {
            cards += BoardCard(c.agent, if (n === root) null else displayTitle(n.agent))
            walk(c)
        }
    }
    walk(root)
    BoardSection(root.agent, root.children.map { it.agent }, cards)
}

/** What the board shows: the forest to list, the unconnected sessions and the connection. [total] counts all agents, before the project filter. */
internal class BoardView(
    val nodes: List<AgentNode>,
    val unconnected: List<UnconnectedSession>,
    val connected: Boolean,
    val now: Instant,
    val total: Int,
    val state: ConnState = ConnState.Stopped,
)

/** The same visibility rule as the tool window ([visibleAgents], "Show agents from all projects"). */
internal fun boardView(
    agents: Collection<AgentSummary>,
    state: ConnState,
    unconnected: List<UnconnectedSession>,
    showAll: Boolean,
    bases: List<String>,
    repoRoots: List<String>,
    now: Instant,
    overrides: AgentOverrides = AgentOverrides(),
): BoardView {
    val connected = state is ConnState.Connected
    val visibleIds = visibleAgents(agents, bases, showAll, overrides.hidden, repoRoots, overrides.pinned).map { it.agentId }.toSet()
    return BoardView(
        buildTree(agents) { it.agentId in visibleIds },
        if (connected) unconnected.filter { unconnectedVisible(it, bases, showAll) } else emptyList(),
        connected,
        now,
        agents.size,
        state,
    )
}

/**
 * The board: a section per session with its subagents as cards in a wrapping grid, finished sessions collapsed to a
 * line, the sessions Subvisor can't see at the bottom, and the agent picked with *Open* or *Result* in a detail pane at
 * the right. Cards and sections are reused by id. Everything runs on the EDT; [start] begins following the
 * connection, and [dispose] stops it.
 */
internal class BoardPanel(private val project: Project, private val scope: CoroutineScope) : Disposable {
    private val connection = service<SubvisorConnection>()
    private val filter = ProjectFilter(project, scope)
    private val visibility = project.service<AgentVisibility>()
    private val tick = MutableStateFlow(0)

    private val detail: AgentDetailPanel = AgentDetailPanel(project, scope) { id -> open(id) }

    private val cards = LinkedHashMap<String, AgentCard>()
    private val sections = LinkedHashMap<String, SectionView>()

    /** Sections the developer opened or closed, over the default (open unless finished). */
    private val expandedByUser = mutableMapOf<String, Boolean>()

    /** First lines of finished agents' results, by agent id; the ids being fetched, and the failed fetches per id. EDT only. */
    private val resultTexts = mutableMapOf<String, String>()
    private val fetching = mutableSetOf<String>()
    private val failures = mutableMapOf<String, Int>()

    /** `agent.result` calls started for card lines (tests). */
    internal var resultRequests = 0
        private set
    private var last: BoardView? = null

    private val content = ScrollContent()
    private val unconnectedBox = JPanel().apply {
        layout = BoxLayout(this, BoxLayout.Y_AXIS)
        border = JBUI.Borders.empty(8, 12)
    }
    private val empty = JBPanelWithEmptyText()
    private val pages = CardLayout()
    private val clearFinished = ActionLink(SubvisorBundle.message("toolwindow.clearFinished")) {
        visibility.clearFinished(connection.agents.value.values)
    }
    private val pageStack = JPanel(pages).apply {
        add(empty, EMPTY)
        add(ScrollPaneFactory.createScrollPane(content, true), CONTENT)
    }
    private val board = JPanel(BorderLayout()).apply {
        add(JPanel(FlowLayout(FlowLayout.RIGHT, JBUI.scale(8), JBUI.scale(2))).apply { add(clearFinished) }, BorderLayout.NORTH)
        add(pageStack, BorderLayout.CENTER)
    }

    val component: JComponent = OnePixelSplitter(false, "Subvisor.Board.Splitter", 0.6f).apply {
        firstComponent = board
        secondComponent = detail.component
    }

    init {
        Disposer.register(this, detail)
        pages.show(pageStack, EMPTY)
    }

    /** Follows the connection: at most one rebuild per [THROTTLE]. */
    fun start() {
        scope.launch {
            while (true) {
                delay(TICK)
                tick.value++
            }
        }
        scope.launch {
            combine(
                combine(connection.agents, connection.state, connection.unconnected, ::Triple),
                SubvisorSettings.getInstance().showAllProjectsFlow,
                filter.bases,
                filter.repoRoots,
                combine(tick, visibility.overrides) { _, o -> o },
            ) { (agents, state, unconnected), showAll, bases, roots, overrides ->
                visibility.retain(agents.keys)
                boardView(agents.values, state, unconnected, showAll, bases, roots, Instant.now(), overrides)
            }
                .conflate()
                .collect { v ->
                    withContext(Dispatchers.EDT) { render(v) }
                    // Agents change on every event (lastActivity): rebuild at most this often.
                    delay(THROTTLE)
                }
        }
    }

    fun render(v: BoardView) {
        last = v
        val sectionData = boardSections(v.nodes)
        val liveCards = sectionData.flatMap { it.cards }
        for (bc in liveCards) {
            cards.getOrPut(bc.agent.agentId) { AgentCard(::onButton) }
                .update(bc.agent, bc.parentTitle, resultTexts[bc.agent.agentId], v.connected, v.now)
            if (v.connected && bc.agent.state in TERMINAL_STATES && bc.agent.hasResult) fetchResultLine(bc.agent.agentId)
        }
        val liveIds = liveCards.map { it.agent.agentId }.toSet()
        cards.keys.retainAll(liveIds)
        resultTexts.keys.retainAll(liveIds)
        failures.keys.retainAll(liveIds)
        sections.keys.retainAll(sectionData.map { it.root.agentId }.toSet())
        val views = sectionData.map { s ->
            sections.getOrPut(s.root.agentId) { SectionView(s.root.agentId) }.also {
                it.update(s, s.cards.map { c -> cards.getValue(c.agent.agentId).component }, v.connected, expanded(s))
            }
        }

        unconnectedBox.removeAll()
        v.unconnected.forEach { u ->
            unconnectedBox.add(JBLabel(unconnectedText(u) + "  " + unconnectedHint(), IconLoader.getDisabledIcon(AllIcons.RunConfigurations.TestIgnored), JBLabel.LEFT).apply {
                foreground = UIUtil.getContextHelpForeground()
                isEnabled = false
                alignmentX = Component.LEFT_ALIGNMENT
            })
        }
        val wanted = views.map { it.component } + if (v.unconnected.isEmpty()) emptyList() else listOf(unconnectedBox)
        if (content.components.toList() != wanted) {
            content.removeAll()
            wanted.forEach { content.add(it) }
        }
        empty.emptyText.text = emptyListText(v.state, v.total)
        pages.show(pageStack, if (wanted.isEmpty()) EMPTY else CONTENT)
        content.revalidate()
        content.repaint()
    }

    private fun expanded(s: BoardSection) = expandedByUser[s.root.agentId] ?: !s.finished

    private fun toggleSection(id: String) {
        val s = last?.let { boardSections(it.nodes) }?.firstOrNull { it.root.agentId == id } ?: return
        expandedByUser[id] = !expanded(s)
        last?.let(::render)
    }

    private fun onButton(button: CardButton, a: AgentSummary) {
        when (button) {
            CardButton.Pause -> call("agent.pause", a, "action.pause")
            CardButton.Resume -> call("agent.resume", a, "action.resume")
            CardButton.Stop -> call("agent.stop", a, "action.stop.soft")
            CardButton.Open -> open(a.agentId)
            CardButton.Result -> {
                open(a.agentId)
                detail.viewResult(a.agentId)
            }
            CardButton.Copy -> copyResult(a)
        }
    }

    private fun open(agentId: String) {
        detail.show(agentId)
    }

    private fun call(method: String, a: AgentSummary, labelKey: String) {
        runAgentAction(project, a, labelKey) { connection.call<AgentIdParams, AgentStateResult>(method, AgentIdParams(a.agentId)) }
    }

    private fun copyResult(a: AgentSummary) {
        runAgentAction(project, a, "result.copy") {
            val r = connection.call<AgentIdParams, AgentResult>("agent.result", AgentIdParams(a.agentId))
            withContext(Dispatchers.EDT) { CopyPasteManager.getInstance().setContents(StringSelection(r.text)) }
        }
    }

    /**
     * Fetches a finished agent's result for the card's line: once at a time, and not again after [MAX_FAILURES]
     * failures (the line stays empty). The bookkeeping is EDT only; a success redraws through the throttled path.
     */
    private fun fetchResultLine(agentId: String) {
        if (agentId in resultTexts || agentId in fetching || (failures[agentId] ?: 0) >= MAX_FAILURES) return
        fetching += agentId
        resultRequests++
        scope.launch {
            val text = try {
                connection.call<AgentIdParams, AgentResult>("agent.result", AgentIdParams(agentId)).text
            } catch (e: kotlinx.coroutines.CancellationException) {
                throw e
            } catch (_: Exception) {
                null
            }
            withContext(Dispatchers.EDT) {
                fetching -= agentId
                if (agentId !in cards) return@withContext
                if (text != null) resultTexts[agentId] = text else failures[agentId] = (failures[agentId] ?: 0) + 1
                tick.value++
            }
        }
    }

    override fun dispose() {
        scope.cancel()
    }

    // --- Views, and what the tests look at. ---

    internal fun sectionIds(): List<String> = sections.keys.toList()
    internal fun sectionTitle(id: String): String = sections.getValue(id).titleText
    internal fun sectionMeta(id: String): String = sections.getValue(id).metaText
    internal fun cardIds(sectionId: String): List<String> = sections.getValue(sectionId).cardComponents.mapNotNull { c -> cards.entries.firstOrNull { it.value.component === c }?.key }
    internal fun card(id: String): AgentCard? = cards[id]
    internal fun isExpanded(id: String): Boolean = sections.getValue(id).isExpanded
    internal fun toggle(id: String) = toggleSection(id)
    internal fun grid(id: String): JPanel = sections.getValue(id).grid
    internal fun unconnectedTexts(): List<String> = unconnectedBox.components.filterIsInstance<JBLabel>().map { it.text.substringBefore("  ") }
    internal fun unconnectedHint(): String = dev.subvisor.jetbrains.toolwindow.unconnectedHint()

    private inner class SectionView(private val rootId: String) {
        private val toggle = JBLabel().apply {
            addMouseListener(object : MouseAdapter() {
                override fun mouseClicked(e: MouseEvent) = toggleSection(rootId)
            })
        }
        private val title = JBLabel().apply { font = JBFont.label().asBold() }
        private val meta = JBLabel().apply { foreground = UIUtil.getContextHelpForeground() }
        private val state = JBLabel().apply { foreground = UIUtil.getContextHelpForeground() }
        private val openLink = ActionLink(SubvisorBundle.message("board.card.open")) { open(rootId) }
        private val all = JButton().apply { isVisible = false }
        private var allAction: Action? = null
        private var root: AgentSummary? = null
        val grid = CardGrid()
        var isExpanded = true
            private set
        var cardComponents: List<JComponent> = emptyList()
            private set

        val titleText: String get() = title.text
        val metaText: String get() = meta.text

        val component: JComponent = JPanel(BorderLayout()).apply {
            border = JBUI.Borders.empty(4, 8)
            add(JPanel(BorderLayout()).apply {
                add(JPanel(FlowLayout(FlowLayout.LEFT, JBUI.scale(8), 0)).apply {
                    add(toggle)
                    add(title)
                    add(meta)
                    add(state)
                }, BorderLayout.CENTER)
                add(JPanel(FlowLayout(FlowLayout.RIGHT, JBUI.scale(8), 0)).apply {
                    add(openLink)
                    add(all)
                }, BorderLayout.EAST)
            }, BorderLayout.NORTH)
            add(grid, BorderLayout.CENTER)
            alignmentX = Component.LEFT_ALIGNMENT
        }

        init {
            all.addActionListener {
                val a = root ?: return@addActionListener
                when (allAction) {
                    Action.PauseAll -> call("agent.pause", a, "action.pauseAll")
                    Action.ResumeAll -> call("agent.resume", a, "action.resumeAll")
                    else -> Unit
                }
            }
        }

        fun update(s: BoardSection, cardComponents: List<JComponent>, connected: Boolean, expanded: Boolean) {
            root = s.root
            isExpanded = expanded
            toggle.icon = if (expanded) AllIcons.General.ArrowDown else AllIcons.General.ArrowRight
            title.icon = stateIcon(s.root)
            title.text = displayTitle(s.root)
            meta.text = "(" + listOfNotNull(
                SubvisorBundle.message(if (s.root.origin == AgentOrigin.Subvisor) "board.origin.subvisor" else "board.origin.terminal"),
                s.root.model?.takeIf { it.isNotBlank() },
            ).joinToString(", ") + ")"
            // The counts are of every subagent, nested ones too: the cards.
            val counted = AgentNode(s.root, s.cards.map { AgentNode(it.agent, emptyList()) })
            state.text = listOfNotNull(rowStateText(s.root, Instant.now()), sessionSummaryText(counted)).joinToString(" · ")
            allAction = AgentActions.available(s.root, s.direct).firstOrNull { it == Action.PauseAll || it == Action.ResumeAll }
            all.isVisible = allAction != null
            all.text = SubvisorBundle.message(if (allAction == Action.ResumeAll) "action.resumeAll" else "action.pauseAll")
            all.isEnabled = connected
            if (this.cardComponents != cardComponents) {
                this.cardComponents = cardComponents
                grid.removeAll()
                cardComponents.forEach { grid.add(it) }
            }
            grid.isVisible = expanded && cardComponents.isNotEmpty()
        }
    }
}

/** The sections stacked, as wide as the viewport. */
private class ScrollContent : JPanel(), Scrollable {
    init {
        layout = BoxLayout(this, BoxLayout.Y_AXIS)
    }

    override fun getPreferredScrollableViewportSize(): Dimension = preferredSize
    override fun getScrollableUnitIncrement(r: Rectangle, o: Int, d: Int): Int = JBUI.scale(16)
    override fun getScrollableBlockIncrement(r: Rectangle, o: Int, d: Int): Int = if (o == javax.swing.SwingConstants.VERTICAL) r.height else r.width
    override fun getScrollableTracksViewportWidth(): Boolean = true
    override fun getScrollableTracksViewportHeight(): Boolean = false
}

/** Cards in rows of as many as fit at [MIN_CARD_WIDTH] each (scaled); the width is shared out evenly. */
internal class CardGrid : JPanel(CardGridLayout()) {
    private var lastWidth = 0

    override fun setBounds(x: Int, y: Int, w: Int, h: Int) {
        super.setBounds(x, y, w, h)
        // The height depends on the width: ask for a layout again once the width is known.
        if (w != lastWidth) {
            lastWidth = w
            SwingUtilities.invokeLater { revalidate() }
        }
    }

    companion object {
        const val MIN_CARD_WIDTH = 260
        const val GAP = 8
    }
}

private class CardGridLayout : LayoutManager {
    private val minWidth get() = JBUI.scale(CardGrid.MIN_CARD_WIDTH)
    private val gap get() = JBUI.scale(CardGrid.GAP)

    private fun columns(width: Int) = max(1, (width + gap) / (minWidth + gap))

    private fun cards(parent: Container) = parent.components.filter { it.isVisible }

    override fun addLayoutComponent(name: String?, comp: Component?) {}
    override fun removeLayoutComponent(comp: Component?) {}

    override fun preferredLayoutSize(parent: Container): Dimension {
        val items = cards(parent)
        val insets = parent.insets
        val width = if (parent.width > 0) parent.width else minWidth + insets.left + insets.right
        val cols = columns(width - insets.left - insets.right)
        val rows = (items.size + cols - 1) / cols
        val rowHeight = items.maxOfOrNull { it.preferredSize.height } ?: 0
        return Dimension(minWidth + insets.left + insets.right, insets.top + insets.bottom + rows * rowHeight + max(0, rows - 1) * gap)
    }

    override fun minimumLayoutSize(parent: Container): Dimension = preferredLayoutSize(parent)

    override fun layoutContainer(parent: Container) {
        val items = cards(parent)
        val insets = parent.insets
        val available = parent.width - insets.left - insets.right
        val cols = columns(available)
        val cardWidth = (available - gap * (cols - 1)) / cols
        val rowHeight = items.maxOfOrNull { it.preferredSize.height } ?: 0
        items.forEachIndexed { i, c ->
            c.setBounds(insets.left + (i % cols) * (cardWidth + gap), insets.top + (i / cols) * (rowHeight + gap), cardWidth, rowHeight)
        }
    }
}

private const val MAX_FAILURES = 2
private const val EMPTY = "empty"
private const val CONTENT = "content"
private val TICK = 15.seconds
private val THROTTLE = 250.milliseconds
