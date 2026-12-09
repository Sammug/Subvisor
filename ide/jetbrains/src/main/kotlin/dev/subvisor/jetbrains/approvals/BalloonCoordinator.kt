package dev.subvisor.jetbrains.approvals

import dev.subvisor.protocol.AgentSummary
import dev.subvisor.protocol.Approval
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds

/** The IDE side of [BalloonCoordinator]: projects, tool windows, notifications. Faked in tests. */
internal interface BalloonPlatform<P : Any, B : Any> {
    /** The open projects, and those whose Subvisor tool window lists [agent]. May do I/O: called off the UI context. */
    suspend fun projects(agent: AgentSummary?): Pair<List<P>, Set<P>>

    // The rest is called in the coordinator's (UI) context.
    fun isOpen(project: P): Boolean
    fun shows(project: P, agentId: String): Boolean
    fun lastFocused(): P?
    /** [canApprove]: offer *Approve* (the card could approve: raw input in, not the masked copy). */
    fun post(project: P, approval: Approval, agent: AgentSummary?, canApprove: Boolean): B
    fun expire(balloon: B)
    fun isExpired(balloon: B): Boolean
}

/** Approval ids, bounded (oldest forgotten first). Not thread-safe. */
internal class SeenOnce(private val max: Int = 1000) {
    private val seen = LinkedHashSet<String>()

    /** Adds [id]; true the first time. */
    fun firstTime(id: String): Boolean {
        if (!seen.add(id)) return false
        if (seen.size > max) seen.remove(seen.first())
        return true
    }

    operator fun contains(id: String) = id in seen

    fun forget(id: String) {
        seen.remove(id)
    }
}

/**
 * One balloon per approval id across all open projects (see [ApprovalNotifier]). All state is confined to [scope],
 * which must be single-threaded (the EDT in the IDE).
 *
 * An approval is *done* once its balloon is posted, it is settled, or an open Subvisor tool window showed its agent when
 * it was decided. Until then it is considered again on later [approvals] emissions and when a project opens (e.g. it
 * arrived while no project was open). Whether it is settled is read from [approvals] (the connection's fold), never
 * from [cards], which lags behind it.
 */
internal class BalloonCoordinator<P : Any, B : Any>(
    private val scope: CoroutineScope,
    private val approvals: StateFlow<Map<String, Approval>>,
    private val cards: StateFlow<List<CardModel>>,
    private val agents: StateFlow<Map<String, AgentSummary>>,
    private val platform: BalloonPlatform<P, B>,
    private val agentWait: Duration = 2.seconds,
    private val readyWait: Duration = 3.seconds,
) {
    private val done = SeenOnce()
    private val inFlight = HashSet<String>()

    /** Open balloons by approval id, with their project. Removed when settled or when the project closes. */
    private val balloons = HashMap<String, Pair<P, B>>()

    fun start() {
        scope.launch {
            approvals.collect { pending ->
                considerAll(pending.keys)
                (balloons.keys - pending.keys).forEach { id -> balloons.remove(id)?.let { platform.expire(it.second) } }
            }
        }
    }

    /** In [scope]'s context. */
    fun projectOpened() {
        considerAll(approvals.value.keys)
    }

    /**
     * In [scope]'s context, while [project] still counts as open: expires its balloons and posts each again elsewhere
     * (unless the developer had closed it). [project] is only referenced until those decisions are made.
     */
    fun projectClosing(project: P) {
        val moved = balloons.filterValues { it.first == project }.keys.toList()
        for (id in moved) {
            val (_, balloon) = balloons.remove(id) ?: continue
            val dismissed = platform.isExpired(balloon)
            platform.expire(balloon)
            if (!dismissed) {
                done.forget(id)
                consider(id, exclude = project)
            }
        }
    }

    private fun considerAll(ids: Collection<String>) {
        for (id in ids) if (id !in done && id !in balloons) consider(id, exclude = null)
    }

    private fun consider(id: String, exclude: P?) {
        if (!inFlight.add(id)) return
        scope.launch {
            try {
                decide(id, exclude)
            } finally {
                inFlight -= id
            }
        }
    }

    private suspend fun decide(id: String, exclude: P?) {
        val first = approvals.value[id] ?: return settled(id)
        // An agent first seen through this very event has no cwd yet; agents.list fills it in a moment later.
        val agent = withTimeoutOrNull(agentWait) {
            agents.first { m -> m[first.agentId]?.let { it.cwd.isNotEmpty() || it.repoRoot != null } == true }
        }?.get(first.agentId) ?: agents.value[first.agentId]
        // Approve in the balloon only once the card could be approved too (raw input in, or the gate passed). The
        // card may not exist yet: wait for it, giving up only when the approval is settled, or after readyWait.
        val ready = withTimeoutOrNull(readyWait) {
            cards.first { l -> id !in approvals.value || l.any { it.approval.approvalId == id && it.inputReady } }
        }
        if (id !in approvals.value) return settled(id)
        val card = ready?.find { it.approval.approvalId == id }
        val approval = card?.approval ?: approvals.value[id] ?: return settled(id)
        val canApprove = card != null && card.inputReady && !card.inputMasked
        val (projects, listing) = platform.projects(agent)
        if (id !in approvals.value) return settled(id)
        if (id in balloons) return
        val open = projects.filter { it != exclude && platform.isOpen(it) }
        if (open.isEmpty()) return // not done: considered again when a project opens
        val target = balloonProject(open, { platform.shows(it, first.agentId) }, { it in listing }, platform.lastFocused())
        if (target != null) balloons[id] = target to platform.post(target, approval, agent, canApprove)
        done.firstTime(id) // posted, or shown in an open tool window
    }

    private fun settled(id: String) {
        done.firstTime(id)
    }
}
