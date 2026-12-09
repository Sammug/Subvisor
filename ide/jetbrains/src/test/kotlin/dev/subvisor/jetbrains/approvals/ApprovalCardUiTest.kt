package dev.subvisor.jetbrains.approvals

import com.intellij.testFramework.fixtures.BasePlatformTestCase
import dev.subvisor.jetbrains.toolwindow.CardsScrollPane
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.Approval
import dev.subvisor.protocol.ApprovalDecision
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/** The card's buttons, headless: built and clicked on the EDT, with a fake answer. */
class ApprovalCardUiTest : BasePlatformTestCase() {
    private lateinit var scope: CoroutineScope
    private val outcomes = mutableListOf<(RespondOutcome) -> Unit>()
    private val decisions = mutableListOf<ApprovalDecision>()

    override fun setUp() {
        super.setUp()
        scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    }

    override fun tearDown() {
        try {
            scope.cancel()
        } finally {
            super.tearDown()
        }
    }

    private val approval = Approval(
        agentId = "ag_1",
        approvalId = "ap_1",
        filePath = null,
        origin = AgentOrigin.Subvisor,
        requestedAt = "2026-12-04T10:00:00Z",
        toolInput = buildJsonObject { put("command", "ls") },
        toolName = "Bash",
    )

    private fun card(model: CardModel) = ApprovalCard(project, scope, model) { _, _, decision, _, onOutcome ->
        decisions += decision
        outcomes += onOutcome
    }.also { it.update(model, "Agent", null) }

    fun testRepeatedIdenticalFailureReenablesButtons() {
        val failed = CardModel(approval, CardStatus.Failed("Subvisor is not running"))
        val card = card(failed)
        assertTrue(card.approve.isEnabled)

        // Click, fail; the panel renders nothing new (it skips a model equal to the last one), and click again.
        repeat(2) { round ->
            card.approve.doClick()
            assertFalse("disabled right after the click", card.approve.isEnabled)
            assertFalse(card.reject.isEnabled)
            outcomes.last()(RespondOutcome.Failed)
            assertTrue("re-enabled after failure ${round + 1}", card.approve.isEnabled)
            assertTrue(card.reject.isEnabled)
        }
        assertEquals(listOf(ApprovalDecision.Allow, ApprovalDecision.Allow), decisions)
    }

    fun testSentStaysDisabled() {
        val card = card(CardModel(approval, CardStatus.Pending))
        card.approve.doClick()
        outcomes.single()(RespondOutcome.Sent)
        assertFalse(card.approve.isEnabled)
        card.update(CardModel(approval, CardStatus.Sending), "Agent", null)
        assertFalse(card.approve.isEnabled)
        assertFalse(card.reject.isEnabled)
    }

    fun testMaskedInputNote() {
        val card = card(CardModel(approval, CardStatus.Pending, inputReady = true, inputMasked = true))
        assertTrue(card.maskedNote.isVisible)
        assertEquals("Showing masked input — the full input hasn't arrived", card.maskedNote.text)
        card.update(CardModel(approval, CardStatus.Pending), "Agent", null)
        assertFalse(card.maskedNote.isVisible)
    }

    /** Many cards scroll inside a capped area: they can't squeeze the agent's output to nothing. */
    fun testCardsAreaHeightIsCapped() {
        val tall = javax.swing.JPanel().apply { preferredSize = java.awt.Dimension(300, 5000) }
        val pane = CardsScrollPane(tall)
        val parent = javax.swing.JPanel(null).apply { setSize(400, 1000); add(pane) }
        assertTrue(pane.preferredSize.height <= parent.height * 0.4 + 1)
        assertEquals(pane.preferredSize.height, pane.maximumSize.height)
        // A short list takes only what it needs.
        val short = CardsScrollPane(javax.swing.JPanel().apply { preferredSize = java.awt.Dimension(300, 80) })
        javax.swing.JPanel(null).apply { setSize(400, 1000); add(short) }
        assertTrue(short.preferredSize.height in 80..120)
    }

    fun testOriginHintOnCard() {
        val card = card(CardModel(approval, CardStatus.Pending))
        assertEquals("The agent waits for your answer.", card.hint.text)
        val term = approval.copy(origin = AgentOrigin.Terminal)
        card.update(CardModel(term, CardStatus.Pending), "Agent", null, timeoutSecs = 30)
        assertEquals("The terminal prompt appears after 30 s if you don't answer here.", card.hint.text)
    }

    fun testApproveDisabledUntilRawInput() {
        val card = card(CardModel(approval, CardStatus.Pending, inputReady = false))
        assertFalse(card.approve.isEnabled)
        assertTrue("reject needs no raw input", card.reject.isEnabled)
        card.approve.doClick()
        assertTrue("no answer sent", decisions.isEmpty())
        card.update(CardModel(approval, CardStatus.Pending, inputReady = true), "Agent", null)
        assertTrue(card.approve.isEnabled)
    }
}
