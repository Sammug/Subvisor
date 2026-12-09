package dev.subvisor.jetbrains.approvals

import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.AgentSummary
import dev.subvisor.protocol.Approval
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.Executors
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds

/** [BalloonCoordinator] against fake projects ("app", "lib") on a single-threaded "UI" dispatcher. */
class BalloonCoordinatorTest {
    private val executor = Executors.newSingleThreadExecutor()
    private val ui = executor.asCoroutineDispatcher()
    private val scope = CoroutineScope(SupervisorJob() + ui)

    @After
    fun tearDown() {
        scope.cancel()
        executor.shutdownNow()
    }

    class Balloon(val project: String, val approvalId: String, val canApprove: Boolean = true) {
        var expired = false
    }

    private inner class FakePlatform : BalloonPlatform<String, Balloon> {
        @Volatile var open = listOf("app", "lib")
        @Volatile var listing = setOf("app")
        @Volatile var shown: Pair<String, String>? = null // project to agent
        @Volatile var focused: String? = null
        val posted = java.util.Collections.synchronizedList(mutableListOf<Balloon>())

        override suspend fun projects(agent: AgentSummary?) = open to listing
        override fun isOpen(project: String) = project in open
        override fun shows(project: String, agentId: String) = shown == project to agentId
        override fun lastFocused() = focused
        override fun post(project: String, approval: Approval, agent: AgentSummary?, canApprove: Boolean) =
            Balloon(project, approval.approvalId, canApprove).also { posted += it }
        override fun expire(balloon: Balloon) {
            balloon.expired = true
        }
        override fun isExpired(balloon: Balloon) = balloon.expired
    }

    private val platform = FakePlatform()
    private val approvals = MutableStateFlow<Map<String, Approval>>(emptyMap())
    private val cards = MutableStateFlow<List<CardModel>>(emptyList())
    private val agents = MutableStateFlow(mapOf("ag_1" to agent()))
    private val coordinator = BalloonCoordinator(scope, approvals, cards, agents, platform, agentWait = 200.milliseconds, readyWait = 1.seconds)

    private fun approval(id: String) = Approval("ag_1", id, null, AgentOrigin.Subvisor, "2026-12-04T10:00:00Z", null, "Bash")

    private fun agent() = AgentSummary(
        agentId = "ag_1", cwd = "/work/app", hasPid = true, lastActivity = "2026-12-04T10:00:00Z",
        origin = AgentOrigin.Subvisor, pendingApprovals = 1, queuedMessages = 0, state = AgentState.AwaitingApproval, title = "Fix",
    )

    private fun pending(vararg ids: String, ready: Boolean = true) {
        approvals.value = ids.associateWith { approval(it) }
        cards.value = ids.map { CardModel(approval(it), CardStatus.Pending, inputReady = ready) }
    }

    private suspend fun awaitPosts(n: Int) = withTimeout(5.seconds) { while (platform.posted.size < n) delay(20) }

    /** Lets the coordinator run whatever it would do now. */
    private suspend fun settle() {
        delay(300)
        withContext(ui) {}
    }

    @Test
    fun cards_lagging_behind_approvals_still_post_one_balloon(): Unit = runBlocking {
        coordinator.start()
        settle()
        // The approval is folded; ApprovalCards (an async stateIn) hasn't caught up yet.
        approvals.value = mapOf("ap_1" to approval("ap_1"))
        settle()
        cards.value = listOf(CardModel(approval("ap_1"), CardStatus.Pending, inputReady = true))
        awaitPosts(1)
        // Later emissions don't post it again.
        approvals.value = approvals.value + ("ap_0" to approval("ap_0")) - "ap_0"
        settle()
        assertEquals(listOf("ap_1"), platform.posted.map { it.approvalId })
        assertEquals("app", platform.posted.single().project)
    }

    /** The balloon offers Approve only when the card could: not while the input shown is still the masked copy. */
    @Test
    fun masked_input_posts_balloon_without_approve(): Unit = runBlocking {
        coordinator.start()
        approvals.value = mapOf("ap_1" to approval("ap_1"), "ap_2" to approval("ap_2"))
        cards.value = listOf(
            CardModel(approval("ap_1"), CardStatus.Pending, inputReady = true, inputMasked = true),
            CardModel(approval("ap_2"), CardStatus.Pending, inputReady = true),
        )
        awaitPosts(2)
        assertEquals(mapOf("ap_1" to false, "ap_2" to true), platform.posted.associate { it.approvalId to it.canApprove })
    }

    @Test
    fun resolved_before_ready_posts_nothing_and_expires_on_resolve(): Unit = runBlocking {
        coordinator.start()
        pending("ap_1", ready = false)
        settle()
        pending() // resolved before the raw input arrived
        settle()
        assertTrue(platform.posted.isEmpty())

        pending("ap_2")
        awaitPosts(1)
        pending()
        settle()
        assertTrue("expired once resolved", platform.posted.single().expired)
    }

    @Test
    fun no_project_open_waits_for_one(): Unit = runBlocking {
        platform.open = emptyList()
        coordinator.start()
        pending("ap_1")
        settle()
        assertTrue(platform.posted.isEmpty())

        platform.open = listOf("lib")
        platform.listing = emptySet()
        withContext(ui) { coordinator.projectOpened() }
        awaitPosts(1)
        assertEquals("lib", platform.posted.single().project)
    }

    @Test
    fun project_closing_moves_its_balloon(): Unit = runBlocking {
        platform.listing = setOf("app", "lib")
        platform.focused = "app"
        coordinator.start()
        pending("ap_1")
        awaitPosts(1)
        assertEquals("app", platform.posted[0].project)

        // During projectClosing the closing project is still listed as open.
        withContext(ui) { coordinator.projectClosing("app") }
        awaitPosts(2)
        assertTrue(platform.posted[0].expired)
        assertEquals("lib", platform.posted[1].project)
        settle()
        assertEquals(2, platform.posted.size)
    }

    @Test
    fun shown_in_a_tool_window_posts_nothing(): Unit = runBlocking {
        platform.shown = "lib" to "ag_1"
        coordinator.start()
        pending("ap_1")
        settle()
        settle()
        assertTrue(platform.posted.isEmpty())
    }
}
