package dev.helm.jetbrains.toolwindow

import com.intellij.icons.AllIcons
import com.intellij.openapi.application.EDT
import com.intellij.openapi.components.service
import com.intellij.openapi.project.Project
import com.intellij.openapi.util.IconLoader
import com.intellij.ui.CollectionListModel
import com.intellij.ui.ColoredListCellRenderer
import com.intellij.ui.ScrollPaneFactory
import com.intellij.ui.SimpleTextAttributes
import com.intellij.ui.components.JBLabel
import com.intellij.ui.components.JBList
import com.intellij.util.ui.JBUI
import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.daemon.TERMINAL_STATES
import dev.helm.jetbrains.dispatch.HelmGitInfo
import dev.helm.jetbrains.hooks.HooksManager
import dev.helm.jetbrains.hooks.showTerminalHint
import dev.helm.jetbrains.rpc.ConnState
import dev.helm.jetbrains.ui.connectTerminalSessions
import dev.helm.jetbrains.rpc.HelmConnection
import dev.helm.jetbrains.settings.HelmSettings
import dev.helm.protocol.AgentOrigin
import dev.helm.protocol.AgentState
import dev.helm.protocol.AgentSummary
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.awt.BorderLayout
import java.nio.file.InvalidPathException
import java.nio.file.Path
import java.time.Duration
import java.time.Instant
import java.time.format.DateTimeParseException
import javax.swing.Icon
import javax.swing.JComponent
import javax.swing.JList
import javax.swing.JPanel
import javax.swing.ListSelectionModel
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds

/**
 * The agent list: every agent [HelmConnection] knows, filtered to this project (unless "show all projects", see
 * [visibleAgents]) and sorted by [sortAgents]. Rows listed despite the filter (pending approval, picked by *Review*)
 * are marked "other project". Greyed while not connected: kept agents' states may be stale then.
 */
internal class AgentListPanel(
    private val project: Project,
    scope: CoroutineScope,
    /** Called on the EDT with the selected agent's id, or null when nothing is selected. */
    private val onSelect: (String?) -> Unit,
) {
    private val connection = service<HelmConnection>()
    private val hooks = service<HooksManager>()
    private val model = CollectionListModel<AgentSummary>()
    private val list = JBList(model)
    private val banner = JBLabel(HelmBundle.message("list.disconnected"), AllIcons.General.Warning, JBLabel.LEFT).apply {
        border = JBUI.Borders.empty(4, 8)
        isVisible = false
    }

    /** Agents hidden by "Clear finished" (local to this window). */
    private val hidden = mutableSetOf<String>()

    /** Agents passed to [select]: listed whatever the project filter (local to this window). */
    private val pinned = mutableSetOf<String>()

    /** Listed rows outside this project (marked by the renderer). */
    private var outside: Set<String> = emptySet()

    /** Bumped to re-render without an agent change: relative times, "Clear finished". */
    private val tick = MutableStateFlow(0)
    private var connected = false
    private var updating = false
    private var selectedId: String? = null
    private var pendingSelect: String? = null

    /** When [pendingSelect] was asked for (`System.nanoTime`); it is given up after [PENDING_SELECT_TTL]. */
    private var pendingSince = 0L

    /** The project's base path as opened and, once resolved off the EDT, its canonical form (symlinks resolved). */
    private val bases = MutableStateFlow(listOfNotNull(project.basePath?.let { path(it)?.toString() }))

    /** The project's git repository root (and its canonical form), resolved off the EDT; empty until Git knows it. */
    private val repoRoots = MutableStateFlow<List<String>>(emptyList())

    val component: JComponent = JPanel(BorderLayout()).apply {
        add(banner, BorderLayout.NORTH)
        add(ScrollPaneFactory.createScrollPane(list, true), BorderLayout.CENTER)
    }

    init {
        list.selectionMode = ListSelectionModel.SINGLE_SELECTION
        list.cellRenderer = Renderer()
        list.addListSelectionListener { if (!it.valueIsAdjusting && !updating) selectionChanged() }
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
                combine(connection.agents, connection.state, ::Pair),
                HelmSettings.getInstance().showAllProjectsFlow,
                bases,
                repoRoots,
                tick,
            ) { (agents, state), showAll, bases, roots, _ -> View(agents, state, showAll, bases, roots) }
                .conflate()
                .collect { v ->
                    withContext(Dispatchers.EDT) { render(v) }
                    // Agents change on every event (lastActivity): re-sort at most this often.
                    delay(THROTTLE)
                }
        }
    }

    /**
     * Selects [agentId] now, or as soon as it shows up (a new agent from Take over is listed a moment later). It is
     * listed from now on whatever the project filter, until a later "Clear Finished" (un-hidden if one hid it).
     */
    fun select(agentId: String) {
        if (pinned.add(agentId) or hidden.remove(agentId)) tick.value++
        val i = model.items.indexOfFirst { it.agentId == agentId }
        if (i >= 0) {
            pendingSelect = null
            list.selectedIndex = i
            list.ensureIndexIsVisible(i)
        } else {
            pendingSelect = agentId
            pendingSince = System.nanoTime()
        }
    }

    /** Hides every agent that has finished. Agents that finish later stay until the next clear. */
    fun clearFinished() {
        hidden += connection.agents.value.values.filter { it.state in TERMINAL_STATES }.map { it.agentId }
        tick.value++
    }

    private class View(
        val agents: Map<String, AgentSummary>,
        val state: ConnState,
        val showAll: Boolean,
        val bases: List<String>,
        val repoRoots: List<String>,
    )

    private fun render(v: View) {
        val agents = v.agents
        connected = v.state is ConnState.Connected
        banner.isVisible = !connected && agents.isNotEmpty()
        list.emptyText.text = emptyListText(v.state, agents.size)
        if (showTerminalHint(hooks.cached.value)) {
            list.emptyText.appendLine(HelmBundle.message("list.hint.terminal") + " ")
            list.emptyText.appendText(HelmBundle.message("list.hint.terminal.link"), SimpleTextAttributes.LINK_PLAIN_ATTRIBUTES) {
                connectTerminalSessions(project)
            }
        }
        hidden.retainAll(agents.keys)
        pinned.retainAll(agents.keys)
        val visible = visibleAgents(agents.values, v.bases, v.showAll, hidden, v.repoRoots, pinned)
        outside = if (v.showAll) emptySet() else visible.filter { !inThisProject(it, v.bases, v.repoRoots) }.map { it.agentId }.toSet()
        if (visible != model.items) {
            updating = true
            try {
                model.replaceAll(visible)
                val i = visible.indexOfFirst { it.agentId == selectedId }
                if (i >= 0) list.selectedIndex = i else list.clearSelection()
            } finally {
                updating = false
            }
        } else {
            list.repaint() // relative times, greyed state
        }
        pendingSelect?.let {
            when {
                visible.any { a -> a.agentId == it } -> select(it)
                System.nanoTime() - pendingSince > PENDING_SELECT_TTL.inWholeNanoseconds -> pendingSelect = null
            }
        }
        selectionChanged()
    }

    private fun selectionChanged() {
        val id = list.selectedValue?.agentId
        if (id != selectedId) {
            selectedId = id
            onSelect(id)
        }
    }

    private inner class Renderer : ColoredListCellRenderer<AgentSummary>() {
        override fun customizeCellRenderer(
            list: JList<out AgentSummary>,
            value: AgentSummary,
            index: Int,
            selected: Boolean,
            hasFocus: Boolean,
        ) {
            val grey = !connected
            val icon = stateIcon(value)
            setIcon(if (grey) IconLoader.getDisabledIcon(icon) else icon)
            val title = displayTitle(value).let { if (it.length > TITLE_MAX) it.take(TITLE_MAX - 1) + "…" else it }
            append(title, if (grey) SimpleTextAttributes.GRAYED_ATTRIBUTES else SimpleTextAttributes.REGULAR_ATTRIBUTES)
            append("  ")
            append(
                HelmBundle.message(if (value.origin == AgentOrigin.Helm) "list.origin.helm" else "list.origin.terminal"),
                SimpleTextAttributes.GRAYED_SMALL_ATTRIBUTES,
            )
            if (value.agentId in outside) {
                append("  ")
                append(HelmBundle.message("list.otherProject"), SimpleTextAttributes.GRAYED_SMALL_ATTRIBUTES)
            }
            append("  ")
            val approval = value.pendingApprovals > 0 || value.state == AgentState.AwaitingApproval
            append(
                stateText(value),
                if (approval && !grey) SimpleTextAttributes.REGULAR_BOLD_ATTRIBUTES else SimpleTextAttributes.GRAYED_ATTRIBUTES,
            )
            append("  ")
            append(relativeTime(value.lastActivity, Instant.now()), SimpleTextAttributes.GRAYED_ATTRIBUTES)
            toolTipText = value.cwd.ifEmpty { null }
        }
    }

    private companion object {
        val TICK = 15.seconds
        val REPO_RETRY = 5.seconds
        val REPO_REFRESH = 60.seconds
        val THROTTLE = 250.milliseconds
        const val TITLE_MAX = 60
        val PENDING_SELECT_TTL = 10.seconds

        fun stateIcon(a: AgentSummary): Icon = when {
            a.pendingApprovals > 0 || a.state == AgentState.AwaitingApproval -> AllIcons.General.Warning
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

/** The agent's title; agents first seen through events have none yet. */
internal fun displayTitle(a: AgentSummary): String = a.title.ifBlank { a.agentId }

/** `approval (N)` while approvals are pending, else the state. */
internal fun stateText(a: AgentSummary): String = when {
    a.pendingApprovals > 0 -> HelmBundle.message("list.state.approval", a.pendingApprovals.toString())
    a.state == AgentState.AwaitingApproval -> HelmBundle.message("list.state.awaitingApproval")
    else -> a.state.value
}

/** Awaiting approval first, then running, then idle, then the rest; most recent activity first within each. */
internal fun sortAgents(agents: Collection<AgentSummary>): List<AgentSummary> =
    agents.sortedWith(compareBy<AgentSummary> { rank(it) }.thenByDescending { instantOrEpoch(it.lastActivity) })

private fun rank(a: AgentSummary): Int = when {
    a.pendingApprovals > 0 || a.state == AgentState.AwaitingApproval -> 0
    a.state == AgentState.Running -> 1
    a.state == AgentState.Idle -> 2
    else -> 3
}

/** Whether the agent's `repoRoot` or `cwd` is under [basePath]. Everything is, without a base path. */
internal fun inProject(a: AgentSummary, basePath: String?): Boolean {
    if (basePath.isNullOrEmpty()) return true
    val base = path(basePath) ?: return true
    return listOfNotNull(a.repoRoot, a.cwd).any { p -> p.isNotEmpty() && path(p)?.startsWith(base) == true }
}

/**
 * Whether the agent belongs to this project: under any of [bases] (the project path as opened and its canonical
 * form), or in the project's git repository ([repoRoots], the root as Git4Idea reports it and its canonical form).
 * The second covers worktree agents of a project in a subdirectory of its repository: they run under
 * `<repo>/.helm/worktrees/<agentId>/…`, outside the project directory. Without a base path, every agent does.
 */
internal fun inThisProject(a: AgentSummary, bases: List<String>, repoRoots: List<String>): Boolean {
    if (bases.isEmpty() || bases.any { inProject(a, it) }) return true
    val root = a.repoRoot?.let(::path) ?: return false
    return repoRoots.any { path(it) == root }
}

/**
 * The agents to list, sorted: those not [hidden] ("Clear Finished") that are [inThisProject] (or all, with
 * [showAll]), plus, whatever the filter, every agent with a pending approval (its card must be reachable) and every
 * [pinned] one (picked by *Review*, *Send to Helm…* or Take over; picking one un-hides it).
 */
internal fun visibleAgents(
    agents: Collection<AgentSummary>,
    bases: List<String>,
    showAll: Boolean,
    hidden: Set<String>,
    repoRoots: List<String> = emptyList(),
    pinned: Set<String> = emptySet(),
): List<AgentSummary> = sortAgents(
    agents.filter { a ->
        a.agentId !in hidden &&
            (a.agentId in pinned || showAll || a.pendingApprovals > 0 || inThisProject(a, bases, repoRoots))
    },
)

/** The list's empty text: why nothing is listed. [total] counts all agents, before the project filter. */
internal fun emptyListText(state: ConnState, total: Int): String = HelmBundle.message(
    when (state) {
        is ConnState.Connected -> if (total == 0) "list.empty.connected" else "list.empty.filtered"
        ConnState.Connecting -> "list.empty.connecting"
        ConnState.Stopped -> "list.empty.stopped"
    },
)

/** `now`, `12s`, `3m`, `1h`, `2d`; empty when [ts] doesn't parse. */
internal fun relativeTime(ts: String, now: Instant): String {
    val t = instantOrNull(ts) ?: return ""
    val s = Duration.between(t, now).seconds
    // Plain strings, not MessageFormat numbers: no locale grouping.
    return when {
        s < 5 -> HelmBundle.message("time.now")
        s < 60 -> HelmBundle.message("time.seconds", s.toString())
        s < 3600 -> HelmBundle.message("time.minutes", (s / 60).toString())
        s < 86400 -> HelmBundle.message("time.hours", (s / 3600).toString())
        else -> HelmBundle.message("time.days", (s / 86400).toString())
    }
}

private fun path(s: String): Path? = try {
    Path.of(s).normalize()
} catch (_: InvalidPathException) {
    null
}

/** [p] with symlinks resolved (I/O: not on the EDT), or null when it doesn't exist. */
internal fun realPath(p: String): String? = try {
    Path.of(p).toRealPath().toString()
} catch (_: java.io.IOException) {
    null
} catch (_: InvalidPathException) {
    null
}

private fun instantOrNull(ts: String): Instant? = try {
    Instant.parse(ts)
} catch (_: DateTimeParseException) {
    null
}

private fun instantOrEpoch(ts: String): Instant = instantOrNull(ts) ?: Instant.EPOCH
