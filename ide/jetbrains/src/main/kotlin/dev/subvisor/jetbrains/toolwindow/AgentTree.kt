package dev.subvisor.jetbrains.toolwindow

import dev.subvisor.jetbrains.SubvisorBundle
import dev.subvisor.jetbrains.daemon.TERMINAL_STATES
import dev.subvisor.protocol.AgentKind
import dev.subvisor.protocol.AgentState
import dev.subvisor.jetbrains.rpc.ConnState
import dev.subvisor.protocol.AgentSummary
import dev.subvisor.protocol.UnconnectedSession
import java.nio.file.InvalidPathException
import java.nio.file.Path
import java.time.Duration
import java.time.Instant
import java.time.format.DateTimeParseException

// The daemon always sends the subagent fields, but they are nullable in the generated types: a null `kind` is a
// session. Use these, never the raw fields or `kind != Session`.

val AgentSummary.isSubagent: Boolean get() = kind == AgentKind.Subagent
val AgentSummary.toolCallsOrZero: Long get() = toolCalls ?: 0
val AgentSummary.isPausing: Boolean get() = pausing == true
val AgentSummary.isBackground: Boolean get() = background == true
val AgentSummary.hasResult: Boolean get() = resultAvailable == true
val AgentSummary.runningSubagentsOrZero: Long get() = runningSubagents ?: 0

/** An agent with its subagents (themselves nested the same way). */
data class AgentNode(val agent: AgentSummary, val children: List<AgentNode>)

/**
 * The agents as a forest. Roots are sessions, and subagents whose parent isn't known; children are ordered by
 * `startedAt`, roots by [sortAgents]. A root is listed when it or any descendant is [visible]; a child is listed
 * when it or any of its descendants is.
 */
fun buildTree(agents: Collection<AgentSummary>, visible: (AgentSummary) -> Boolean): List<AgentNode> {
    val byId = agents.associateBy { it.agentId }
    val childrenOf = agents.filter { it.isSubagent && it.parentAgentId in byId && it.parentAgentId != it.agentId }
        .groupBy { it.parentAgentId }
    fun build(a: AgentSummary, seen: Set<String>): AgentNode? {
        val kids = childrenOf[a.agentId].orEmpty()
            .filter { it.agentId !in seen }
            .sortedBy { instantOrEpoch(it.startedAt ?: it.lastActivity) }
            .mapNotNull { build(it, seen + it.agentId) }
        return if (visible(a) || kids.isNotEmpty()) AgentNode(a, kids) else null
    }
    val roots = agents.filter { !it.isSubagent || it.parentAgentId !in byId || it.parentAgentId == it.agentId }
    return sortAgents(roots).mapNotNull { build(it, setOf(it.agentId)) }
}

/** The node's descendants: how many in all, and how many of them haven't finished. */
fun subagentCounts(node: AgentNode): Pair<Int, Int> {
    var total = 0
    var running = 0
    fun walk(n: AgentNode) {
        for (c in n.children) {
            total++
            if (c.agent.state !in TERMINAL_STATES) running++
            walk(c)
        }
    }
    walk(node)
    return total to running
}

/** `Paused · {m}m left` for a paused agent with a hold deadline (`pauseDeadline`, set when the hold began). */
fun pauseLeft(a: AgentSummary, now: Instant): String? {
    if (a.state != AgentState.Paused) return null
    val deadline = a.pauseDeadline?.let(::instantOrNull) ?: return null
    val seconds = maxOf(0L, Duration.between(now, deadline).seconds)
    return SubvisorBundle.message("subagent.pausedLeft", ((seconds + 59) / 60).toString())
}

/**
 * How long the agent has run: from `startedAt` to [now], or to its last activity once it has finished (the tree row,
 * the detail header and the board card agree). Null without a start.
 */
fun elapsedText(a: AgentSummary, now: Instant): String? {
    val until = if (a.state in TERMINAL_STATES) instantOrNull(a.lastActivity) ?: now else now
    return a.startedAt?.let { relativeTime(it, until) }?.ifEmpty { null }
}

/**
 * The subagent detail header, one line each: the description; `{subagentType} · {model}` (either may be missing);
 * `{n} tool calls · {elapsed since it started}`; and `Pausing…` / `Paused · {m}m left` when relevant.
 */
fun subagentHeaderLines(a: AgentSummary, now: Instant): List<String> {
    val tools = a.toolCallsOrZero
    val toolText = SubvisorBundle.message(if (tools == 1L) "detail.subagent.toolCalls.one" else "detail.subagent.toolCalls.many", tools.toString())
    val elapsed = elapsedText(a, now)
    val paused = if (a.isPausing) SubvisorBundle.message("subagent.pausing") else pauseLeft(a, now)
    return listOfNotNull(
        displayTitle(a),
        listOfNotNull(a.subagentType?.takeIf { it.isNotBlank() }, a.model?.takeIf { it.isNotBlank() }).joinToString(" · ").ifEmpty { null },
        if (elapsed == null) toolText else SubvisorBundle.message("detail.subagent.toolCallsElapsed", toolText, elapsed),
        paused,
    )
}

/** `waiting on 1 subagent`, `waiting on {n} subagents`: a session whose turn is over but whose subagents run on. */
fun waitingText(n: Int): String = SubvisorBundle.message(if (n == 1) "subagent.waiting.one" else "subagent.waiting.many", n.toString())

/** `Pausing…` once a pause is asked for, `Paused · {m}m left` while held, else [stateText]. */
fun rowStateText(a: AgentSummary, now: Instant): String = when {
    a.isPausing -> SubvisorBundle.message("subagent.pausing")
    else -> pauseLeft(a, now) ?: stateText(a)
}

/**
 * A subagent row after its description: `{model} · {current tool | elapsed} · {n} tools`. While pausing or paused the
 * state takes the place of the tool.
 */
fun subagentDetailText(a: AgentSummary, now: Instant): String {
    val activity = when {
        a.isPausing -> rowStateText(a, now)
        a.state == AgentState.Paused -> pauseLeft(a, now) ?: a.state.value
        else -> a.currentTool?.takeIf { it.isNotBlank() } ?: elapsedText(a, now)
    }
    val tools = a.toolCallsOrZero
    return listOfNotNull(
        a.model?.takeIf { it.isNotBlank() },
        activity,
        SubvisorBundle.message(if (tools == 1L) "subagent.tools.one" else "subagent.tools.many", tools.toString()),
    ).joinToString(" · ")
}

/** `N subagents (k running)`, or `waiting on k subagents` for an idle session whose subagents run on; null without any. */
fun sessionSummaryText(node: AgentNode): String? {
    val (total, running) = subagentCounts(node)
    if (total == 0) return null
    if (node.agent.state == AgentState.Idle && running > 0) return waitingText(running)
    return SubvisorBundle.message(if (total == 1) "subagent.count.one" else "subagent.count.many", total.toString(), running.toString())
}

/** A running `claude` that doesn't report to Subvisor: `claude in {cwd}`. */
fun unconnectedText(s: UnconnectedSession): String = SubvisorBundle.message("unconnected.row", s.cwd)

fun unconnectedHint(): String = SubvisorBundle.message("unconnected.hint")

/** Whether an unconnected session's cwd is under one of the project's [bases] (everything without a base, or with [showAll]). */
internal fun unconnectedVisible(s: UnconnectedSession, bases: List<String>, showAll: Boolean): Boolean {
    if (showAll || bases.isEmpty()) return true
    val cwd = path(s.cwd) ?: return false
    return bases.any { b -> path(b)?.let { cwd.startsWith(it) } == true }
}

/** The tree's empty text: why nothing is listed. [total] counts all agents, before the project filter. */
internal fun emptyListText(state: ConnState, total: Int): String = SubvisorBundle.message(
    when (state) {
        is ConnState.Connected -> if (total == 0) "list.empty.connected" else "list.empty.filtered"
        ConnState.Connecting -> "list.empty.connecting"
        ConnState.Stopped -> "list.empty.stopped"
    },
)

/** The agent's title; agents first seen through events have none yet. */
internal fun displayTitle(a: AgentSummary): String = a.title.ifBlank { a.agentId }

/** `approval (N)` while approvals are pending, else the state. */
internal fun stateText(a: AgentSummary): String = when {
    a.pendingApprovals > 0 -> SubvisorBundle.message("list.state.approval", a.pendingApprovals.toString())
    a.state == AgentState.AwaitingApproval -> SubvisorBundle.message("list.state.awaitingApproval")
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
 * `<repo>/.subvisor/worktrees/<agentId>/…`, outside the project directory. Without a base path, every agent does.
 */
internal fun inThisProject(a: AgentSummary, bases: List<String>, repoRoots: List<String>): Boolean {
    if (bases.isEmpty() || bases.any { inProject(a, it) }) return true
    val root = a.repoRoot?.let(::path) ?: return false
    return repoRoots.any { path(it) == root }
}

/**
 * The agents to list, sorted: those not [hidden] ("Clear Finished") that are [inThisProject] (or all, with
 * [showAll]), plus, whatever the filter, every agent with a pending approval (its card must be reachable) and every
 * [pinned] one (picked by *Review*, *Send to Subvisor…* or Take over; picking one un-hides it).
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

/** `now`, `12s`, `3m`, `1h`, `2d`; empty when [ts] doesn't parse. */
internal fun relativeTime(ts: String, now: Instant): String {
    val t = instantOrNull(ts) ?: return ""
    val s = Duration.between(t, now).seconds
    // Plain strings, not MessageFormat numbers: no locale grouping.
    return when {
        s < 5 -> SubvisorBundle.message("time.now")
        s < 60 -> SubvisorBundle.message("time.seconds", s.toString())
        s < 3600 -> SubvisorBundle.message("time.minutes", (s / 60).toString())
        s < 86400 -> SubvisorBundle.message("time.hours", (s / 3600).toString())
        else -> SubvisorBundle.message("time.days", (s / 86400).toString())
    }
}

internal fun path(s: String): Path? = try {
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
