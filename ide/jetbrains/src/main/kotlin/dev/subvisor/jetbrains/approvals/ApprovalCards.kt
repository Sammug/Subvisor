package dev.subvisor.jetbrains.approvals

import com.intellij.openapi.components.Service
import com.intellij.openapi.components.service
import com.intellij.openapi.diagnostic.logger
import dev.subvisor.jetbrains.rpc.SubvisorConnection
import dev.subvisor.jetbrains.rpc.RpcException
import dev.subvisor.jetbrains.rpc.call
import dev.subvisor.jetbrains.toolwindow.AgentActions
import dev.subvisor.jetbrains.toolwindow.str
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.Approval
import dev.subvisor.protocol.ApprovalDecision
import dev.subvisor.protocol.ApprovalResolver
import dev.subvisor.protocol.ApprovalRespondParams
import dev.subvisor.protocol.Event
import dev.subvisor.protocol.EventKind
import java.time.Instant
import java.time.format.DateTimeParseException
import java.util.concurrent.ConcurrentHashMap
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** Where a card is in answering its approval. Only [Pending] and [Failed] cards can be answered. */
sealed interface CardStatus {
    data object Pending : CardStatus

    /** `approval.respond` is in flight, or was sent and `approval.resolved` hasn't been folded yet. */
    data object Sending : CardStatus

    /** The daemon said `APPROVAL_RESOLVED`: someone answered first, or it was settled otherwise. Shown briefly. */
    data object AlreadyAnswered : CardStatus

    /** The daemon said `APPROVAL_NOT_FOUND` (e.g. it restarted). Shown briefly. */
    data object NoLongerPending : CardStatus

    /**
     * A terminal session's approval timed out (no IDE answer within the daemon's timeout): Claude Code shows its
     * terminal prompt now. Shown for a while, also when it was being answered here.
     */
    data object AnswerInTerminal : CardStatus

    /** [attempt] counts this card's failures, so two failures in a row never compare equal (and are both rendered). */
    data class Failed(val reason: String, val attempt: Int = 1) : CardStatus
}

/**
 * A card. [inputReady]: the approval's raw input has arrived from `approvals.list` (or the gate expired); until then
 * the card shows the redacted event copy and cannot be approved (it can be rejected). [inputMasked]: the gate
 * expired but the input shown is still the redacted copy.
 */
data class CardModel(val approval: Approval, val status: CardStatus, val inputReady: Boolean = true, val inputMasked: Boolean = false) {
    val actionable: Boolean get() = status == CardStatus.Pending || status is CardStatus.Failed
    val canApprove: Boolean get() = actionable && inputReady
}

enum class RespondOutcome { Sent, Ignored, AlreadyAnswered, NoLongerPending, AnswerInTerminal, Failed }

/**
 * The approval cards: one per pending approval of [approvals] (`SubvisorConnection.approvals`, the connection's fold of
 * `approvals.list` and the approval events), with the state of answering it. Shared by every tool window and the
 * notifications, so an answer given in one place disables it everywhere.
 *
 * A card goes when the connection folds `approval.resolved`, whoever answered. Answering a card that is no longer
 * pending, or that is being answered, sends nothing. An `APPROVAL_RESOLVED` reply (it was answered elsewhere just
 * before) shows "Already answered" for [linger], then the card goes even if the event hasn't arrived yet.
 *
 * A terminal session's approval resolved as `timedOut` ([resolutions]) shows "No longer pending — answer in the
 * terminal" for [terminalLinger] instead of just going (spec §5.4), and so does a late answer to it.
 */
@Service(Service.Level.APP)
class ApprovalCards internal constructor(
    private val scope: CoroutineScope,
    private val approvals: StateFlow<Map<String, Approval>>,
    /** `SubvisorConnection.redactedApprovals`. */
    private val redacted: StateFlow<Set<String>> = MutableStateFlow(emptySet()),
    private val linger: Duration = DEFAULT_LINGER,
    /** How long Approve waits for the raw input before allowing it anyway. */
    private val inputGate: Duration = DEFAULT_INPUT_GATE,
    /** `SubvisorConnection.liveEvents`: `approval.resolved` events, emitted after [approvals] dropped the approval. */
    private val resolutions: Flow<Event> = emptyFlow(),
    private val terminalLinger: Duration = DEFAULT_TERMINAL_LINGER,
    private val send: suspend (ApprovalRespondParams) -> Unit,
) {
    /** Used by the platform. */
    constructor(scope: CoroutineScope) : this(
        scope,
        service<SubvisorConnection>().approvals,
        service<SubvisorConnection>().redactedApprovals,
        DEFAULT_LINGER,
        DEFAULT_INPUT_GATE,
        service<SubvisorConnection>().liveEvents,
        DEFAULT_TERMINAL_LINGER,
        { p -> service<SubvisorConnection>().call<ApprovalRespondParams, JsonObject>("approval.respond", p) },
    )

    /** Redacted approvals whose [inputGate] has passed since they appeared (bounded). */
    private val gateExpired = MutableStateFlow<Set<String>>(emptySet())

    /**
     * Status overrides by approval id: anything but [CardStatus.Pending], or [Local.Dismissed]. Never removed once the
     * approval is settled ([cards] may not have seen it settle yet, and would show it again as pending); only the
     * oldest beyond [MAX_OVERRIDES] are dropped. Insertion-ordered.
     */
    private val local = MutableStateFlow<Map<String, Local>>(emptyMap())

    private sealed interface Local {
        /** Shown with [status]; for the brief statuses, after [approval] is no longer pending too. */
        data class Shown(val approval: Approval, val status: CardStatus) : Local

        /** Hidden, also while [approvals] still lists it. */
        data object Dismissed : Local
    }

    /** The cards, oldest request first. */
    val cards: StateFlow<List<CardModel>> = combine(approvals, local, redacted, gateExpired) { pending, overrides, _, _ ->
        val shown = pending.values.mapNotNull { a ->
            val ready = inputReady(a.approvalId)
            val masked = ready && a.approvalId in redacted.value
            when (val o = overrides[a.approvalId]) {
                null -> CardModel(a, CardStatus.Pending, ready, masked)
                is Local.Shown -> CardModel(a, o.status, ready, masked)
                Local.Dismissed -> null
            }
        }
        val brief = overrides.values.filterIsInstance<Local.Shown>()
            .filter { it.approval.approvalId !in pending && it.status.isBrief() }
            .map { CardModel(it.approval, it.status) }
        // As instants: ISO timestamps with and without fractional seconds don't sort as text.
        (shown + brief).sortedWith(compareBy({ requestedAt(it.approval) }, { it.approval.approvalId }))
    }.stateIn(scope, SharingStarted.Eagerly, emptyList())

    /**
     * Approvals seen pending, so the answer-in-terminal card can still be shown once [approvals] dropped one: only
     * their card text ([slim]), each forgotten when its `approval.resolved` arrives (bounded, for those that never
     * get one, e.g. dropped with a lost connection).
     */
    private val seen = object : LinkedHashMap<String, Approval>() {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, Approval>) = size > MAX_OVERRIDES
    }

    /** Terminal approvals resolved as `timedOut` (bounded). */
    private val timedOut = object : LinkedHashMap<String, Unit>() {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, Unit>) = size > MAX_OVERRIDES
    }

    init {
        scope.launch {
            approvals.collect { m -> synchronized(seen) { for ((id, a) in m) if (id !in seen) seen[id] = slim(a) } }
        }
        scope.launch {
            // Never suspends per event (liveEvents drops the oldest for a slow collector).
            resolutions.collect { ev -> if (ev.kind == EventKind.ApprovalResolved) onResolved(ev) }
        }
        scope.launch {
            val timed = HashSet<String>()
            redacted.collect { ids ->
                for (id in ids) {
                    if (!timed.add(id)) continue
                    launch {
                        delay(inputGate)
                        gateExpired.update { s -> (s + id).let { if (it.size > MAX_OVERRIDES) it.drop(it.size - MAX_OVERRIDES).toSet() else it } }
                    }
                }
                if (timed.size > MAX_OVERRIDES) timed.retainAll(ids)
            }
        }
    }

    /**
     * Whether [approvalId]'s raw input is in [approvals], or [inputGate] has passed. Reads [redacted]'s current value
     * (it is set before a redacted approval is added and cleared after the raw input is in), so it never says ready
     * early for a card built from the redacted copy.
     */
    private fun inputReady(approvalId: String): Boolean = approvalId !in redacted.value || approvalId in gateExpired.value

    /**
     * Answers [approvalId] with [decision] (and [message], the reason for a deny). A no-op ([RespondOutcome.Ignored])
     * unless its card is pending or failed: no stale answer is ever sent for an approval the connection no longer lists.
     * `allow` is also ignored until the raw input is in ([CardModel.inputReady]).
     */
    suspend fun respond(approvalId: String, decision: ApprovalDecision, message: String? = null): RespondOutcome {
        val approval = approvals.value[approvalId] ?: return RespondOutcome.Ignored
        if (decision == ApprovalDecision.Allow && !inputReady(approvalId)) return RespondOutcome.Ignored
        var claimed = false
        local.update { m ->
            val current = m[approvalId]
            claimed = current == null || (current is Local.Shown && current.status is CardStatus.Failed)
            if (claimed) capped(m + (approvalId to Local.Shown(approval, CardStatus.Sending))) else m
        }
        if (!claimed) return RespondOutcome.Ignored
        return try {
            send(ApprovalRespondParams(approvalId, decision, message?.ifBlank { null }))
            RespondOutcome.Sent
        } catch (e: CancellationException) {
            local.update { it - approvalId }
            throw e
        } catch (e: RpcException) {
            when {
                e.code == APPROVAL_RESOLVED && isTimedOut(approvalId) ->
                    show(approval, CardStatus.AnswerInTerminal, terminalLinger).let { RespondOutcome.AnswerInTerminal }
                e.code == APPROVAL_RESOLVED -> show(approval, CardStatus.AlreadyAnswered, linger).let { RespondOutcome.AlreadyAnswered }
                e.code == APPROVAL_NOT_FOUND -> show(approval, CardStatus.NoLongerPending, linger).let { RespondOutcome.NoLongerPending }
                else -> failed(approval, e)
            }
        } catch (e: Exception) {
            failed(approval, e)
        }
    }

    /** A terminal approval that timed out: "answer in the terminal", whatever the card showed. */
    private fun onResolved(ev: Event) {
        val p = ev.payload as? JsonObject
        val id = p.str("approvalId") ?: return
        val kept = synchronized(seen) { seen.remove(id) }
        if (p.str("by") != ApprovalResolver.TimedOut.value) return
        val approval = kept ?: approvals.value[id]?.let(::slim) ?: return
        if (approval.origin != AgentOrigin.Terminal) return
        synchronized(timedOut) { timedOut[id] = Unit }
        if (local.value[id] == Local.Dismissed) return
        show(approval, CardStatus.AnswerInTerminal, terminalLinger)
    }

    /** What is remembered of approvals for the answer-in-terminal status (tests). */
    internal fun retained(): Map<String, Approval> = synchronized(seen) { LinkedHashMap(seen) }

    /** [a] with only what its card text shows ([cardText]): never a `Write`'s content or an edit's strings. */
    private fun slim(a: Approval): Approval {
        val input = a.toolInput as? JsonObject ?: return a.copy(toolInput = null)
        val kept = input.filterKeys { it in CARD_KEYS }.mapValues { (_, v) ->
            val s = (v as? JsonPrimitive)?.takeIf { it.isString }?.content
            if (s != null && s.length > SLIM_MAX) JsonPrimitive(s.take(SLIM_MAX - 1) + "…") else v
        }
        return a.copy(toolInput = JsonObject(kept))
    }

    private fun isTimedOut(id: String) = synchronized(timedOut) { id in timedOut }

    private fun capped(m: Map<String, Local>): Map<String, Local> =
        if (m.size <= MAX_OVERRIDES) m else m.entries.drop(m.size - MAX_OVERRIDES).associate { it.toPair() }

    /** Shows [approval]'s card with a brief [status] for [duration], then hides it for good. */
    private fun show(approval: Approval, status: CardStatus, duration: Duration) {
        val id = approval.approvalId
        val shown = Local.Shown(approval, status)
        local.update { capped(it + (id to shown)) }
        scope.launch {
            delay(duration)
            // Hidden for good, also if approval.resolved hasn't arrived yet; unless another status replaced this one.
            local.update { m -> if (m[id] == shown) m + (id to Local.Dismissed) else m }
        }
    }

    /** Failures so far per approval (for [CardStatus.Failed.attempt]). */
    private val failures = ConcurrentHashMap<String, Int>()

    private fun failed(approval: Approval, e: Exception): RespondOutcome {
        if (failures.size > MAX_OVERRIDES) failures.keys.retainAll(approvals.value.keys)
        val attempt = failures.merge(approval.approvalId, 1, Int::plus) ?: 1
        LOG.info("approval.respond ${approval.approvalId} failed: ${e.message}")
        val failed = CardStatus.Failed(AgentActions.describe(e), attempt)
        local.update { m -> m + (approval.approvalId to Local.Shown(approval, failed)) }
        return RespondOutcome.Failed
    }

    private fun requestedAt(a: Approval): Instant = try {
        Instant.parse(a.requestedAt)
    } catch (_: DateTimeParseException) {
        Instant.EPOCH
    }

    private fun CardStatus.isBrief() =
        this == CardStatus.AlreadyAnswered || this == CardStatus.NoLongerPending || this == CardStatus.AnswerInTerminal

    companion object {
        private val LOG = logger<ApprovalCards>()
        const val APPROVAL_NOT_FOUND = -32007
        const val APPROVAL_RESOLVED = -32008
        private val DEFAULT_LINGER = 2.seconds
        private const val MAX_OVERRIDES = 1000
        private val DEFAULT_INPUT_GATE = 1.seconds

        /** The `toolInput` keys [cardText] shows. */
        private val CARD_KEYS = setOf("command", "description", "file_path", "notebook_path")
        private const val SLIM_MAX = 1000

        /** Long enough to be read by someone who looks over after the timeout. */
        private val DEFAULT_TERMINAL_LINGER = 10.seconds
    }
}
