package dev.subvisor.jetbrains.approvals

import dev.subvisor.jetbrains.rpc.SubvisorConnection
import dev.subvisor.jetbrains.rpc.NotConnected
import dev.subvisor.jetbrains.rpc.RpcException
import dev.subvisor.jetbrains.rpc.TestDaemon
import dev.subvisor.jetbrains.rpc.call
import dev.subvisor.jetbrains.toolwindow.str
import dev.subvisor.jetbrains.rpc.request
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.Approval
import dev.subvisor.protocol.ApprovalDecision
import dev.subvisor.protocol.ApprovalRespondParams
import dev.subvisor.protocol.Event
import dev.subvisor.protocol.EventKind
import java.util.Collections
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class ApprovalCardTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private lateinit var scope: CoroutineScope

    @Before
    fun setUp() {
        scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    }

    @After
    fun tearDown() {
        scope.cancel()
    }

    /**
     * Another window answers first. The connection folds `approval.resolved`, the card goes, and a click on it
     * afterwards sends nothing (Review Focus #3). Runs the real `subvisor serve --enable-fake` and `subvisor hook`.
     */
    @Test
    fun resolved_elsewhere_removes_card(): Unit = runBlocking {
        val daemon = TestDaemon(tmp)
        try {
            val info = daemon.start()
            val conn = SubvisorConnection(scope, daemon.discovery)
            TestDaemon.connected(conn, info.pid)
            val sent = AtomicInteger()
            val cards = ApprovalCards(scope, conn.approvals, linger = 50.milliseconds) { p ->
                sent.incrementAndGet()
                conn.call<ApprovalRespondParams, JsonObject>("approval.respond", p)
            }
            val agentId = daemon.dispatch(scope, tmp.root)
            val target = tmp.root.resolve("New.kt").path
            val hook = daemon.permissionRequest(agentId, "Write", """{"file_path":"$target","content":"class New\n"}""")

            val card = withTimeout(10.seconds) { cards.cards.first { l -> l.any { it.approval.agentId == agentId } } }
                .single { it.approval.agentId == agentId }
            assertEquals(CardStatus.Pending, card.status)
            // The preview comes from the listed (unredacted) input and the file on disk (missing here).
            assertEquals(PreviewResult.Diff("", "class New\n", target), loadPreview(card.approval, cwd = null))

            // Another IDE window answers.
            val other = daemon.client(scope, approvals = true)
            try {
                other.request<ApprovalRespondParams, JsonObject>(
                    "approval.respond",
                    ApprovalRespondParams(card.approval.approvalId, ApprovalDecision.Deny, "not now"),
                )
            } finally {
                other.close()
            }

            withTimeout(5.seconds) { cards.cards.first { l -> l.none { it.approval.approvalId == card.approval.approvalId } } }
            assertEquals(RespondOutcome.Ignored, cards.respond(card.approval.approvalId, ApprovalDecision.Allow))
            assertEquals("a resolved card sends nothing", 0, sent.get())

            assertTrue("hook did not exit", hook.waitFor(10, TimeUnit.SECONDS))
            val out = hook.inputStream.readBytes().decodeToString()
            assertTrue(out, out.contains("\"behavior\":\"deny\""))
        } finally {
            daemon.close()
        }
    }

    /**
     * The headless version of the manual check: an `Edit` request shows a card with a diff against the file on disk,
     * Approve sends `allow`, the hook prints it, and the main connection's live events carry the request and the
     * resolution (what [EditRefresher] follows).
     */
    @Test
    fun approve_from_card_allows_hook(): Unit = runBlocking {
        val daemon = TestDaemon(tmp)
        try {
            val info = daemon.start()
            val conn = SubvisorConnection(scope, daemon.discovery)
            TestDaemon.connected(conn, info.pid)
            val live = Collections.synchronizedList(mutableListOf<Event>())
            scope.launch(start = CoroutineStart.UNDISPATCHED) { conn.liveEvents.collect { live += it } }
            // A long gate: the card can only become approvable through the real approvals.list upgrade.
            val cards = ApprovalCards(scope, conn.approvals, conn.redactedApprovals, inputGate = 60.seconds) { p ->
                conn.call<ApprovalRespondParams, JsonObject>("approval.respond", p)
            }
            val file = tmp.newFile("A.kt").apply { writeText("fun a() = 1\n") }
            val agentId = daemon.dispatch(scope, tmp.root)
            val hook = daemon.permissionRequest(
                agentId,
                "Edit",
                """{"file_path":"${file.path}","old_string":"= 1","new_string":"= 2"}""",
            )

            // Approve only once the raw input from approvals.list is in (not the redacted event copy).
            val card = withTimeout(10.seconds) { cards.cards.first { l -> l.any { it.approval.agentId == agentId && it.inputReady } } }
                .single { it.approval.agentId == agentId }
            assertTrue(card.approval.approvalId !in conn.redactedApprovals.value)
            assertEquals(PreviewResult.Diff("fun a() = 1\n", "fun a() = 2\n", file.path), loadPreview(card.approval, cwd = null))

            assertEquals(RespondOutcome.Sent, cards.respond(card.approval.approvalId, ApprovalDecision.Allow))
            withTimeout(5.seconds) { cards.cards.first { l -> l.none { it.approval.approvalId == card.approval.approvalId } } }
            assertTrue("hook did not exit", hook.waitFor(10, TimeUnit.SECONDS))
            val out = hook.inputStream.readBytes().decodeToString()
            assertTrue(out, out.contains("\"behavior\":\"allow\""))

            withTimeout(5.seconds) { while (synchronized(live) { live.none { it.kind == EventKind.ApprovalResolved } }) delay(50) }
            assertTrue(synchronized(live) { live.any { it.kind == EventKind.ApprovalRequested && it.agentId == agentId } })
        } finally {
            daemon.close()
        }
    }

    @Test
    fun already_answered_reply_shows_already_answered_then_removes(): Unit = runBlocking {
        val approvals = MutableStateFlow(mapOf("ap_1" to approval("ap_1")))
        val cards = ApprovalCards(scope, approvals, linger = 500.milliseconds) {
            throw RpcException(ApprovalCards.APPROVAL_RESOLVED, "approval already resolved", null)
        }
        awaitCards(cards) { it.size == 1 }

        assertEquals(RespondOutcome.AlreadyAnswered, cards.respond("ap_1", ApprovalDecision.Allow))
        awaitCards(cards) { it.singleOrNull()?.status == CardStatus.AlreadyAnswered }
        // Even though approval.resolved hasn't been folded yet, the card goes after the linger and stays gone.
        awaitCards(cards) { it.isEmpty() }
        assertEquals(RespondOutcome.Ignored, cards.respond("ap_1", ApprovalDecision.Allow))
        approvals.value = emptyMap()
        approvals.value = mapOf("ap_2" to approval("ap_2"))
        assertEquals(listOf("ap_2"), awaitCards(cards) { it.size == 1 }.map { it.approval.approvalId })
    }

    /**
     * A terminal session's approval that timed out (the terminal prompt is showing now): its card says to answer in
     * the terminal, briefly, instead of just vanishing. A Subvisor-run agent's (never timed out by the IDE) just goes.
     */
    @Test
    fun terminal_timeout_shows_answer_in_terminal(): Unit = runBlocking {
        val term = approval("ap_t").copy(origin = AgentOrigin.Terminal)
        val approvals = MutableStateFlow(mapOf("ap_t" to term, "ap_h" to approval("ap_h")))
        val resolved = MutableSharedFlow<Event>(extraBufferCapacity = 16)
        val cards = ApprovalCards(scope, approvals, linger = 300.milliseconds, resolutions = resolved, terminalLinger = 300.milliseconds) {}
        awaitCards(cards) { it.size == 2 }

        // As SubvisorConnection does: the approval leaves `approvals`, then the event is emitted.
        approvals.value = emptyMap()
        resolved.emit(resolvedEvent("ap_t", "timedOut"))
        resolved.emit(resolvedEvent("ap_h", "timedOut"))
        val shown = awaitCards(cards) { it.singleOrNull()?.status == CardStatus.AnswerInTerminal }
        assertEquals("ap_t", shown.single().approval.approvalId)
        assertEquals(RespondOutcome.Ignored, cards.respond("ap_t", ApprovalDecision.Allow))
        awaitCards(cards) { it.isEmpty() }
    }

    /**
     * What is remembered of approvals for that status is small (no `Write` content) and forgotten once each is
     * resolved, whoever resolved it.
     */
    @Test
    fun resolved_approvals_are_not_retained(): Unit = runBlocking {
        val content = "x".repeat(100_000)
        val write = approval("ap_w", "Write", buildJsonObject {
            put("file_path", "/p/A.kt")
            put("content", content)
        }).copy(origin = AgentOrigin.Terminal)
        val approvals = MutableStateFlow(mapOf("ap_w" to write, "ap_h" to approval("ap_h")))
        val resolved = MutableSharedFlow<Event>(extraBufferCapacity = 16)
        val cards = ApprovalCards(scope, approvals, linger = 300.milliseconds, resolutions = resolved, terminalLinger = 300.milliseconds) {}
        awaitCards(cards) { it.size == 2 }
        withTimeout(5.seconds) { while (cards.retained().size < 2) delay(20) }
        val kept = cards.retained().getValue("ap_w")
        assertEquals("/p/A.kt", (kept.toolInput as JsonObject).str("file_path"))
        assertNull("no file content kept", (kept.toolInput as JsonObject)["content"])

        approvals.value = emptyMap()
        resolved.emit(resolvedEvent("ap_h", "client"))
        resolved.emit(resolvedEvent("ap_w", "timedOut"))
        // The timed-out terminal one still gets its status, from what was kept.
        val shown = awaitCards(cards) { it.singleOrNull()?.status == CardStatus.AnswerInTerminal }
        assertEquals("/p/A.kt", cardText(shown.single().approval, "x").target)
        withTimeout(5.seconds) { while (cards.retained().isNotEmpty()) delay(20) }
    }

    /** A late click on it: `APPROVAL_RESOLVED` reads "answer in the terminal", not "Already answered". */
    @Test
    fun late_answer_to_timed_out_terminal_approval_says_answer_in_terminal(): Unit = runBlocking {
        val term = approval("ap_t").copy(origin = AgentOrigin.Terminal)
        val approvals = MutableStateFlow(mapOf("ap_t" to term))
        val resolved = MutableSharedFlow<Event>(extraBufferCapacity = 16)
        val reply = CompletableDeferred<Unit>()
        val cards = ApprovalCards(scope, approvals, linger = 2.seconds, resolutions = resolved) {
            reply.await()
            throw RpcException(ApprovalCards.APPROVAL_RESOLVED, "approval already resolved", null)
        }
        awaitCards(cards) { it.size == 1 }
        val outcome = async { cards.respond("ap_t", ApprovalDecision.Allow) }
        awaitCards(cards) { it.singleOrNull()?.status == CardStatus.Sending }
        // The timeout resolves it while the answer is on its way.
        resolved.emit(resolvedEvent("ap_t", "timedOut"))
        awaitCards(cards) { it.singleOrNull()?.status == CardStatus.AnswerInTerminal }
        reply.complete(Unit)
        assertEquals(RespondOutcome.AnswerInTerminal, outcome.await())
        assertEquals(CardStatus.AnswerInTerminal, cards.cards.value.single().status)
    }

    /** The reply came first ("Already answered"); the timeout event that follows corrects it. */
    @Test
    fun timeout_event_after_already_answered_corrects_the_status(): Unit = runBlocking {
        val term = approval("ap_t").copy(origin = AgentOrigin.Terminal)
        val approvals = MutableStateFlow(mapOf("ap_t" to term))
        val resolved = MutableSharedFlow<Event>(extraBufferCapacity = 16)
        val cards = ApprovalCards(scope, approvals, linger = 2.seconds, resolutions = resolved) {
            throw RpcException(ApprovalCards.APPROVAL_RESOLVED, "approval already resolved", null)
        }
        awaitCards(cards) { it.size == 1 }
        assertEquals(RespondOutcome.AlreadyAnswered, cards.respond("ap_t", ApprovalDecision.Allow))
        approvals.value = emptyMap()
        resolved.emit(resolvedEvent("ap_t", "timedOut"))
        awaitCards(cards) { it.singleOrNull()?.status == CardStatus.AnswerInTerminal }
    }

    private fun resolvedEvent(approvalId: String, by: String) = Event(
        agentId = "ag_1",
        kind = EventKind.ApprovalResolved,
        payload = buildJsonObject {
            put("approvalId", approvalId)
            put("by", by)
            put("decision", "none")
        },
        provider = "claude-code",
        seq = 1,
        ts = "2026-12-04T10:00:30Z",
        v = 1,
    )

    @Test
    fun buttons_disable_while_sending(): Unit = runBlocking {
        val approvals = MutableStateFlow(mapOf("ap_1" to approval("ap_1")))
        val release = CompletableDeferred<Unit>()
        val sent = AtomicInteger()
        val cards = ApprovalCards(scope, approvals) {
            sent.incrementAndGet()
            release.await()
        }
        awaitCards(cards) { it.size == 1 }

        val first = async(Dispatchers.Default) { cards.respond("ap_1", ApprovalDecision.Allow) }
        awaitCards(cards) { it.singleOrNull()?.status == CardStatus.Sending }
        assertEquals("a second click while sending is a no-op", RespondOutcome.Ignored, cards.respond("ap_1", ApprovalDecision.Deny))
        release.complete(Unit)
        assertEquals(RespondOutcome.Sent, first.await())
        assertEquals(1, sent.get())
        // Stays disabled until the connection folds approval.resolved.
        assertEquals(CardStatus.Sending, cards.cards.value.single().status)
        approvals.value = emptyMap()
        awaitCards(cards) { it.isEmpty() }
    }

    @Test
    fun failed_send_reenables_card(): Unit = runBlocking {
        val approvals = MutableStateFlow(mapOf("ap_1" to approval("ap_1")))
        val sent = AtomicInteger()
        val cards = ApprovalCards(scope, approvals) {
            if (sent.incrementAndGet() == 1) throw NotConnected()
        }
        awaitCards(cards) { it.size == 1 }
        assertEquals(RespondOutcome.Failed, cards.respond("ap_1", ApprovalDecision.Allow))
        val status = awaitCards(cards) { it.singleOrNull()?.status is CardStatus.Failed }.single().status
        assertEquals(CardStatus.Failed("Not connected to Subvisor"), status)
        assertEquals(RespondOutcome.Sent, cards.respond("ap_1", ApprovalDecision.Allow))
    }

    @Test
    fun repeated_failures_are_distinct(): Unit = runBlocking {
        // Two identical failures in a row must not compare equal, or a view that skips equal states never re-enables.
        val approvals = MutableStateFlow(mapOf("ap_1" to approval("ap_1")))
        val cards = ApprovalCards(scope, approvals) { throw NotConnected() }
        awaitCards(cards) { it.size == 1 }
        assertEquals(RespondOutcome.Failed, cards.respond("ap_1", ApprovalDecision.Allow))
        val first = awaitCards(cards) { it.singleOrNull()?.status is CardStatus.Failed }.single()
        assertEquals(RespondOutcome.Failed, cards.respond("ap_1", ApprovalDecision.Allow))
        val second = awaitCards(cards) { (it.singleOrNull()?.status as? CardStatus.Failed)?.attempt == 2 }.single()
        assertTrue(first != second)
        assertTrue(second.canApprove)
    }

    @Test
    fun approve_waits_for_raw_input(): Unit = runBlocking {
        val approvals = MutableStateFlow(mapOf("ap_1" to approval("ap_1")))
        val redacted = MutableStateFlow(setOf("ap_1"))
        val sent = AtomicInteger()
        val cards = ApprovalCards(scope, approvals, redacted, inputGate = 30.seconds) { sent.incrementAndGet() }
        val card = awaitCards(cards) { it.size == 1 }.single()
        assertEquals(false, card.inputReady)
        assertEquals(false, card.canApprove)
        assertEquals("allow is refused on the redacted copy", RespondOutcome.Ignored, cards.respond("ap_1", ApprovalDecision.Allow))
        assertEquals(0, sent.get())

        redacted.value = emptySet() // approvals.list upgraded it
        awaitCards(cards) { it.singleOrNull()?.canApprove == true }
        assertEquals(RespondOutcome.Sent, cards.respond("ap_1", ApprovalDecision.Allow))
        assertEquals(1, sent.get())
    }

    @Test
    fun approve_allowed_after_input_gate(): Unit = runBlocking {
        // approvals.list never upgrades it (e.g. the refresh failed): Approve is allowed after the gate.
        val approvals = MutableStateFlow(mapOf("ap_1" to approval("ap_1")))
        val redacted = MutableStateFlow(setOf("ap_1"))
        val gated = ApprovalCards(scope, approvals, redacted, inputGate = 200.milliseconds) {}
        val before = awaitCards(gated) { it.size == 1 }.single()
        assertEquals(false, before.inputReady)
        assertEquals("not shown as masked until the gate passes", false, before.inputMasked)
        // After the gate, Approve is possible, and the card says it is showing the masked copy.
        awaitCards(gated) { it.singleOrNull()?.let { c -> c.inputReady && c.inputMasked } == true }
        // The raw input arrives: no longer masked.
        redacted.value = emptySet()
        awaitCards(gated) { it.singleOrNull()?.let { c -> c.inputReady && !c.inputMasked } == true }
        assertEquals(RespondOutcome.Sent, gated.respond("ap_1", ApprovalDecision.Allow))
    }

    @Test
    fun cards_oldest_request_first(): Unit = runBlocking {
        // "…:00.500Z" sorts before "…:00Z" as text, but is later.
        val later = approval("ap_b").copy(requestedAt = "2026-12-04T10:00:00.500Z")
        val earlier = approval("ap_a").copy(requestedAt = "2026-12-04T10:00:00Z")
        val cards = ApprovalCards(scope, MutableStateFlow(mapOf("ap_b" to later, "ap_a" to earlier))) {}
        assertEquals(listOf("ap_a", "ap_b"), awaitCards(cards) { it.size == 2 }.map { it.approval.approvalId })
    }

    @Test
    fun card_text_per_tool() {
        val bash = approval("ap_1", "Bash", buildJsonObject {
            put("command", "./gradlew test")
            put("description", "Run the tests")
        })
        assertEquals(CardText("Bash · Fix the build", "./gradlew test", "Run the tests"), cardText(bash, "Fix the build"))

        val edit = approval("ap_2", "Edit", buildJsonObject {
            put("file_path", "/repo/A.kt")
            put("old_string", "a")
            put("new_string", "b")
        })
        assertEquals(CardText("Edit · ag_1", "/repo/A.kt", null), cardText(edit, "ag_1"))

        val other = approval("ap_3", "WebFetch", buildJsonObject { put("url", "https://example.invalid") })
        assertEquals("https://example.invalid", cardText(other, "x").target)
        assertNull(cardText(approval("ap_4", "Bash", null), "x").detail)
    }

    private suspend fun awaitCards(cards: ApprovalCards, cond: (List<CardModel>) -> Boolean): List<CardModel> =
        withTimeout(5.seconds) { cards.cards.first(cond) }

    private fun approval(id: String, tool: String = "Bash", input: JsonObject? = buildJsonObject { put("command", "ls") }) = Approval(
        agentId = "ag_1",
        approvalId = id,
        filePath = null,
        origin = AgentOrigin.Subvisor,
        requestedAt = "2026-12-04T10:00:00Z",
        toolInput = input,
        toolName = tool,
    )
}
