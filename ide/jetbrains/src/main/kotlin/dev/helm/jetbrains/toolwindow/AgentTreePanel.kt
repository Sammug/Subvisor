package dev.helm.jetbrains.toolwindow

import com.intellij.icons.AllIcons
import com.intellij.notification.NotificationGroupManager
import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionGroup
import com.intellij.openapi.actionSystem.ActionManager
import com.intellij.openapi.application.EDT
import com.intellij.openapi.application.ModalityState
import com.intellij.openapi.application.asContextElement
import com.intellij.openapi.components.service
import com.intellij.openapi.project.Project
import com.intellij.openapi.util.IconLoader
import com.intellij.ui.ColoredTreeCellRenderer
import com.intellij.ui.ScrollPaneFactory
import com.intellij.ui.SimpleTextAttributes
import com.intellij.ui.components.JBLabel
import com.intellij.ui.treeStructure.Tree
import com.intellij.util.ui.JBUI
import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.daemon.TERMINAL_STATES
import dev.helm.jetbrains.dispatch.HelmGitInfo
import dev.helm.jetbrains.hooks.HooksManager
import dev.helm.jetbrains.hooks.showTerminalHint
import dev.helm.jetbrains.rpc.ConnState
import dev.helm.jetbrains.rpc.HelmConnection
import dev.helm.jetbrains.rpc.call
import dev.helm.jetbrains.settings.HelmSettings
import dev.helm.jetbrains.toolwindow.AgentActions.Action
import dev.helm.jetbrains.ui.connectTerminalSessions
import dev.helm.protocol.AgentIdParams
import dev.helm.protocol.AgentOrigin
import dev.helm.protocol.AgentState
import dev.helm.protocol.AgentStateResult
import dev.helm.protocol.AgentSummary
import dev.helm.protocol.UnconnectedSession
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.awt.BorderLayout
import java.awt.event.MouseEvent
import java.time.Instant
import javax.swing.Icon
import javax.swing.JComponent
import javax.swing.JPanel
import javax.swing.JTree
import javax.swing.ToolTipManager
import javax.swing.tree.DefaultMutableTreeNode
import javax.swing.tree.DefaultTreeModel
import javax.swing.tree.DefaultTreeSelectionModel
import javax.swing.tree.TreePath
import javax.swing.tree.TreeSelectionModel
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds

/** What a tree node holds. */
internal sealed interface TreeRow {
    /** What the toolbar and the context menu offer for this row. */
    fun actions(): Set<Action>
}

/** An agent (session or subagent) and its subagents. */
internal data class AgentRow(val node: AgentNode) : TreeRow {
    override fun actions(): Set<Action> = AgentActions.available(node.agent, node.children.map { it.agent })
}

/** A `claude` process that doesn't report to Helm: greyed, no actions, not selectable. */
internal data class UnconnectedRow(val session: UnconnectedSession) : TreeRow {
    override fun actions(): Set<Action> = emptySet()
}

/**
 * The tree's model handling, apart from the platform: rebuilds the nodes on every refresh, keeps what the developer
 * expanded (keyed by agent id; a session shown for the first time, or one that had no subagents, opens) and the
 * selected agent. Unconnected rows can't be selected. Works on any `JTree`.
 */
internal class AgentTreeView(val tree: JTree) {
    private val root = DefaultMutableTreeNode()
    private val model = DefaultTreeModel(root)

    /** Ids listed before: only unknown ones open by default. */
    private val known = mutableSetOf<String>()

    /** True while the model is rebuilt: selection changes then are ours, not the developer's. */
    var updating = false
        private set

    init {
        tree.model = model
        tree.isRootVisible = false
        tree.showsRootHandles = true
        tree.selectionModel = object : DefaultTreeSelectionModel() {
            override fun setSelectionPaths(paths: Array<out TreePath>?) {
                val ok = paths?.filter { selectable(it) }.orEmpty()
                // Clicking a greyed row leaves the selection as it is.
                if (ok.isNotEmpty() || paths.isNullOrEmpty()) super.setSelectionPaths(ok.toTypedArray())
            }

            override fun addSelectionPaths(paths: Array<out TreePath>?) = super.addSelectionPaths(paths?.filter { selectable(it) }?.toTypedArray())
        }.apply { selectionMode = TreeSelectionModel.SINGLE_TREE_SELECTION }
    }

    private fun selectable(p: TreePath) = ((p.lastPathComponent as? DefaultMutableTreeNode)?.userObject as? TreeRow) !is UnconnectedRow

    fun update(nodes: List<AgentNode>, unconnected: List<UnconnectedSession>) {
        val kept = expandedBefore()
        val selected = selectedAgentId()
        updating = true
        try {
            root.removeAllChildren()
            fun add(parent: DefaultMutableTreeNode, n: AgentNode) {
                val node = DefaultMutableTreeNode(AgentRow(n))
                parent.add(node)
                n.children.forEach { add(node, it) }
            }
            nodes.forEach { add(root, it) }
            unconnected.forEach { root.add(DefaultMutableTreeNode(UnconnectedRow(it))) }
            model.reload()
            for (node in agentNodes()) {
                val id = (node.userObject as AgentRow).node.agent.agentId
                if (id in kept || known.add(id)) tree.expandPath(TreePath(node.path))
            }
            selected?.let { pathOf(it) }?.let { tree.selectionPath = it }
        } finally {
            updating = false
        }
    }

    /** The agents that were open: those shown expanded, and those that had nothing to expand yet. */
    private fun expandedBefore(): Set<String> = agentNodes()
        .filter { it.isLeaf || tree.isExpanded(TreePath(it.path)) }
        .map { (it.userObject as AgentRow).node.agent.agentId }
        .toSet()

    private fun agentNodes(): List<DefaultMutableTreeNode> =
        allNodes().filter { it.userObject is AgentRow }

    /** Every node but the root, in display order. */
    private fun allNodes(): List<DefaultMutableTreeNode> =
        root.preorderEnumeration().toList().map { it as DefaultMutableTreeNode }.filter { it !== root }

    /** Every row in display order. */
    fun rows(): List<TreeRow> = allNodes().map { it.userObject as TreeRow }

    fun unconnectedNodes(): List<DefaultMutableTreeNode> = allNodes().filter { it.userObject is UnconnectedRow }

    fun nodeOf(agentId: String): DefaultMutableTreeNode? =
        agentNodes().firstOrNull { (it.userObject as AgentRow).node.agent.agentId == agentId }

    fun pathOf(agentId: String): TreePath? = nodeOf(agentId)?.let { TreePath(it.path) }

    /** The row displayed at [row] (a tree row index), if any. */
    fun rowAt(row: Int): TreeRow? = (tree.getPathForRow(row)?.lastPathComponent as? DefaultMutableTreeNode)?.userObject as? TreeRow

    fun selectedRow(): AgentRow? = (tree.selectionPath?.lastPathComponent as? DefaultMutableTreeNode)?.userObject as? AgentRow

    fun selectedAgentId(): String? = selectedRow()?.node?.agent?.agentId
}

/**
 * The agent tree: every agent [HelmConnection] knows as sessions with their subagents, filtered to this project (unless
 * "show all projects", see [visibleAgents]; a session shows when any of its subagents does), plus greyed rows for
 * `claude` processes that don't report to Helm. Rows listed despite the filter (pending approval, picked by *Review*)
 * are marked "other project". Greyed while not connected: kept agents' states may be stale then.
 */
internal class AgentTreePanel(
    private val project: Project,
    scope: CoroutineScope,
    /** Called on the EDT with the selected agent's id, or null when nothing is selected. */
    private val onSelect: (String?) -> Unit,
    /** *View Result* on a subagent. The default selects it; the detail pane shows its result. */
    onViewResult: ((String) -> Unit)? = null,
) {
    private val connection = service<HelmConnection>()
    private val hooks = service<HooksManager>()
    private val tree = Tree()
    private val view = AgentTreeView(tree)
    private val viewResult: (String) -> Unit = onViewResult ?: ::select
    private val banner = JBLabel(HelmBundle.message("list.disconnected"), AllIcons.General.Warning, JBLabel.LEFT).apply {
        border = JBUI.Borders.empty(4, 8)
        isVisible = false
    }

    /** Agents hidden by "Clear finished" (local to this window). A hidden session's subagents are finished too. */
    private val hidden = mutableSetOf<String>()

    /** Agents passed to [select]: listed whatever the project filter (local to this window). */
    private val pinned = mutableSetOf<String>()

    /** Listed rows outside this project (marked by the renderer). */
    private var outside: Set<String> = emptySet()

    /** Bumped to re-render without an agent change: relative times, "Clear finished". */
    private val tick = MutableStateFlow(0)
    private var connected = false
    private var selectedId: String? = null
    private var pendingSelect: String? = null
    private var shown: Pair<List<AgentNode>, List<UnconnectedSession>>? = null

    /** When [pendingSelect] was asked for (`System.nanoTime`); it is given up after [PENDING_SELECT_TTL]. */
    private var pendingSince = 0L

    /** The project's base path as opened and, once resolved off the EDT, its canonical form (symlinks resolved). */
    private val bases = MutableStateFlow(listOfNotNull(project.basePath?.let { path(it)?.toString() }))

    /** The project's git repository root (and its canonical form), resolved off the EDT; empty until Git knows it. */
    private val repoRoots = MutableStateFlow<List<String>>(emptyList())

    val component: JComponent = JPanel(BorderLayout()).apply {
        val actions = ActionManager.getInstance().getAction(ACTIONS_ID) as ActionGroup
        val toolbar = ActionManager.getInstance().createActionToolbar("HelmAgentTree", actions, true).apply { targetComponent = tree }
        add(
            JPanel(BorderLayout()).apply {
                add(toolbar.component, BorderLayout.NORTH)
                add(banner, BorderLayout.SOUTH)
            },
            BorderLayout.NORTH,
        )
        add(ScrollPaneFactory.createScrollPane(tree, true), BorderLayout.CENTER)
    }

    init {
        tree.cellRenderer = Renderer()
        ToolTipManager.sharedInstance().registerComponent(tree)
        tree.addTreeSelectionListener { if (!view.updating) selectionChanged() }
        installPopup(actionsGroup = ActionManager.getInstance().getAction(ACTIONS_ID) as ActionGroup)
        scope.launch {
            while (true) {
                delay(TICK)
                tick.value++
            }
        }
        scope.launch {
            // `helm hooks status` runs `claude`: app-wide and rate-limited, never on the tick (see HooksManager).
            hooks.refreshIfStale(HooksManager.SHOWN_MAX_AGE)
            hooks.cached.collect { tick.value++ }
        }
        scope.launch(Dispatchers.IO) {
            val real = project.basePath?.let(::realPath) ?: return@launch
            bases.value = (bases.value + real).distinct()
        }
        scope.launch(Dispatchers.IO) {
            // Git4Idea finds the repositories after the project opens: look again until it has, then now and then.
            while (!project.isDisposed) {
                val root = HelmGitInfo.repoRoot(project)
                repoRoots.value = listOfNotNull(root, root?.let(::realPath)).distinct()
                delay(if (root == null) REPO_RETRY else REPO_REFRESH)
            }
        }
        scope.launch {
            combine(
                combine(connection.agents, connection.state, connection.unconnected, ::Triple),
                HelmSettings.getInstance().showAllProjectsFlow,
                bases,
                repoRoots,
                tick,
            ) { (agents, state, unconnected), showAll, bases, roots, _ -> View(agents, state, unconnected, showAll, bases, roots) }
                .conflate()
                .collect { v ->
                    withContext(Dispatchers.EDT) { render(v) }
                    // Agents change on every event (lastActivity): re-sort at most this often.
                    delay(THROTTLE)
                }
        }
    }

    /** The context menu: the toolbar's actions, on the row under the pointer (which it selects). */
    private fun installPopup(actionsGroup: ActionGroup) {
        tree.addMouseListener(object : java.awt.event.MouseAdapter() {
            override fun mousePressed(e: MouseEvent) = popup(e)
            override fun mouseReleased(e: MouseEvent) = popup(e)

            private fun popup(e: MouseEvent) {
                if (!e.isPopupTrigger) return
                val row = tree.getClosestRowForLocation(e.x, e.y)
                val over = row >= 0 && tree.getRowBounds(row)?.let { e.y in it.y until it.y + it.height } == true
                // A greyed row has no actions, and must not leave the previous selection's in the menu.
                if (over && view.rowAt(row) is UnconnectedRow) return
                if (over) tree.setSelectionRow(row)
                ActionManager.getInstance().createActionPopupMenu("HelmAgentTreePopup", actionsGroup).component.show(e.component, e.x, e.y)
            }
        })
    }

    /**
     * Selects [agentId] now, or as soon as it shows up (a new agent from Take over is listed a moment later). It is
     * listed from now on whatever the project filter, until a later "Clear Finished" (un-hidden if one hid it).
     */
    fun select(agentId: String) {
        if (pinned.add(agentId) or hidden.remove(agentId)) tick.value++
        val path = view.pathOf(agentId)
        if (path != null) {
            pendingSelect = null
            tree.selectionPath = path
            tree.scrollPathToVisible(path)
        } else {
            pendingSelect = agentId
            pendingSince = System.nanoTime()
        }
    }

    /** Hides every agent that has finished (a session whose subagents still run stays). Agents that finish later stay until the next clear. */
    fun clearFinished() {
        hidden += connection.agents.value.values.filter { it.state in TERMINAL_STATES }.map { it.agentId }
        tick.value++
    }

    /** Whether [action] applies to the selected row now. *Stop* here is the subagent's; a session's is in the detail pane. */
    fun canRun(action: Action): Boolean {
        val row = view.selectedRow() ?: return false
        if (!connected || action !in row.actions()) return false
        return action != Action.Stop || row.node.agent.isSubagent
    }

    /** Runs [action] on the selected row. EDT. */
    fun run(action: Action) {
        if (!canRun(action)) return
        val a = view.selectedRow()?.node?.agent ?: return
        when (action) {
            Action.Pause, Action.PauseAll -> call("agent.pause", a, "action.pause")
            Action.Resume, Action.ResumeAll -> call("agent.resume", a, "action.resume")
            Action.Stop -> call("agent.stop", a, "action.stop.soft")
            Action.ViewResult -> viewResult(a.agentId)
            else -> Unit // the detail pane's
        }
    }

    /** A pause or resume of a session reaches its subagents in the daemon: one call whatever the row. */
    private fun call(method: String, a: AgentSummary, labelKey: String) {
        project.service<HelmProjectScope>().cs.launch {
            try {
                connection.call<AgentIdParams, AgentStateResult>(method, AgentIdParams(a.agentId))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                withContext(Dispatchers.EDT + ModalityState.nonModal().asContextElement()) {
                    if (project.isDisposed) return@withContext
                    NotificationGroupManager.getInstance().getNotificationGroup("Helm")
                        .createNotification(
                            displayTitle(a),
                            HelmBundle.message("detail.failed", HelmBundle.message(labelKey), AgentActions.describe(e)),
                            NotificationType.WARNING,
                        )
                        .notify(project)
                }
            }
        }
    }

    private class View(
        val agents: Map<String, AgentSummary>,
        val state: ConnState,
        val unconnected: List<UnconnectedSession>,
        val showAll: Boolean,
        val bases: List<String>,
        val repoRoots: List<String>,
    )

    private fun render(v: View) {
        val agents = v.agents
        connected = v.state is ConnState.Connected
        banner.isVisible = !connected && agents.isNotEmpty()
        tree.emptyText.text = emptyListText(v.state, agents.size)
        if (showTerminalHint(hooks.cached.value)) {
            tree.emptyText.appendLine(HelmBundle.message("list.hint.terminal") + " ")
            tree.emptyText.appendText(HelmBundle.message("list.hint.terminal.link"), SimpleTextAttributes.LINK_PLAIN_ATTRIBUTES) {
                connectTerminalSessions(project)
            }
        }
        hidden.retainAll(agents.keys)
        pinned.retainAll(agents.keys)
        val visible = visibleAgents(agents.values, v.bases, v.showAll, hidden, v.repoRoots, pinned)
        val visibleIds = visible.map { it.agentId }.toSet()
        outside = if (v.showAll) emptySet() else visible.filter { !inThisProject(it, v.bases, v.repoRoots) }.map { it.agentId }.toSet()
        val nodes = buildTree(agents.values) { it.agentId in visibleIds }
        val unconnected = if (connected) v.unconnected.filter { unconnectedVisible(it, v.bases, v.showAll) } else emptyList()
        if (shown != nodes to unconnected) {
            shown = nodes to unconnected
            view.update(nodes, unconnected)
        } else {
            tree.repaint() // relative times, greyed state
        }
        pendingSelect?.let {
            when {
                view.pathOf(it) != null -> select(it)
                System.nanoTime() - pendingSince > PENDING_SELECT_TTL.inWholeNanoseconds -> pendingSelect = null
            }
        }
        selectionChanged()
    }

    private fun selectionChanged() {
        val id = view.selectedAgentId()
        if (id != selectedId) {
            selectedId = id
            onSelect(id)
        }
    }

    private inner class Renderer : ColoredTreeCellRenderer() {
        override fun customizeCellRenderer(tree: JTree, value: Any?, selected: Boolean, expanded: Boolean, leaf: Boolean, row: Int, hasFocus: Boolean) {
            when (val r = (value as? DefaultMutableTreeNode)?.userObject) {
                is AgentRow -> agentRow(r.node)
                is UnconnectedRow -> unconnectedRow(r.session)
            }
        }

        private fun agentRow(node: AgentNode) {
            val a = node.agent
            val now = Instant.now()
            val grey = !connected
            val icon = stateIcon(a)
            setIcon(if (grey) IconLoader.getDisabledIcon(icon) else icon)
            val title = displayTitle(a).let { if (it.length > TITLE_MAX) it.take(TITLE_MAX - 1) + "…" else it }
            append(title, if (grey) SimpleTextAttributes.GRAYED_ATTRIBUTES else SimpleTextAttributes.REGULAR_ATTRIBUTES)
            if (a.isSubagent) {
                append("  ")
                append(subagentDetailText(a, now), SimpleTextAttributes.GRAYED_ATTRIBUTES)
                // Waiting on approval or pausing is what to notice in a long list of subagents.
                if (a.pendingApprovals > 0) {
                    append("  ")
                    append(stateText(a), if (grey) SimpleTextAttributes.GRAYED_ATTRIBUTES else SimpleTextAttributes.REGULAR_BOLD_ATTRIBUTES)
                }
            } else {
                append("  ")
                append(
                    HelmBundle.message(if (a.origin == AgentOrigin.Helm) "list.origin.helm" else "list.origin.terminal"),
                    SimpleTextAttributes.GRAYED_SMALL_ATTRIBUTES,
                )
                a.model?.takeIf { it.isNotBlank() }?.let {
                    append("  ")
                    append(it, SimpleTextAttributes.GRAYED_SMALL_ATTRIBUTES)
                }
                if (a.agentId in outside) {
                    append("  ")
                    append(HelmBundle.message("list.otherProject"), SimpleTextAttributes.GRAYED_SMALL_ATTRIBUTES)
                }
                append("  ")
                val approval = a.pendingApprovals > 0 || a.state == AgentState.AwaitingApproval
                append(
                    rowStateText(a, now),
                    if (approval && !grey) SimpleTextAttributes.REGULAR_BOLD_ATTRIBUTES else SimpleTextAttributes.GRAYED_ATTRIBUTES,
                )
                sessionSummaryText(node)?.let {
                    append("  ")
                    append(it, SimpleTextAttributes.GRAYED_ATTRIBUTES)
                }
                append("  ")
                append(relativeTime(a.lastActivity, now), SimpleTextAttributes.GRAYED_ATTRIBUTES)
            }
            toolTipText = a.cwd.ifEmpty { null }
        }

        private fun unconnectedRow(s: UnconnectedSession) {
            setIcon(IconLoader.getDisabledIcon(AllIcons.RunConfigurations.TestIgnored))
            append(unconnectedText(s), SimpleTextAttributes.GRAYED_ATTRIBUTES)
            append("  ")
            append(unconnectedHint(), SimpleTextAttributes.GRAYED_SMALL_ATTRIBUTES)
            toolTipText = unconnectedHint()
        }
    }

    private companion object {
        /** The action group of the toolbar and the context menu (plugin.xml). */
        const val ACTIONS_ID = "Helm.AgentTree"
        val TICK = 15.seconds
        val REPO_RETRY = 5.seconds
        val REPO_REFRESH = 60.seconds
        val THROTTLE = 250.milliseconds
        const val TITLE_MAX = 60
        val PENDING_SELECT_TTL = 10.seconds

        fun stateIcon(a: AgentSummary): Icon = when {
            a.pendingApprovals > 0 || a.state == AgentState.AwaitingApproval -> AllIcons.General.Warning
            a.isPausing -> AllIcons.Actions.Pause
            else -> when (a.state) {
                AgentState.Running -> AllIcons.Actions.Execute
                AgentState.Idle, AgentState.Paused -> AllIcons.Actions.Pause
                AgentState.Created -> AllIcons.RunConfigurations.TestNotRan
                AgentState.Completed -> AllIcons.RunConfigurations.TestPassed
                AgentState.Failed -> AllIcons.RunConfigurations.TestFailed
                AgentState.Killed -> AllIcons.RunConfigurations.TestTerminated
                AgentState.Ended -> AllIcons.RunConfigurations.TestIgnored
                AgentState.AwaitingApproval -> AllIcons.General.Warning
            }
        }
    }
}
