package dev.helm.jetbrains.rpc

import dev.helm.protocol.AgentState
import dev.helm.protocol.Approval
import dev.helm.protocol.ApprovalDecision
import dev.helm.protocol.ApprovalRespondParams
import dev.helm.protocol.DaemonInfo
import dev.helm.protocol.DispatchParams
import dev.helm.protocol.DispatchResult
import dev.helm.protocol.Event
import dev.helm.protocol.EventKind
import dev.helm.protocol.HelloParams
import dev.helm.protocol.HelloResult
import dev.helm.protocol.StatePayload
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File
import java.util.Collections
import java.util.concurrent.TimeUnit
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds

/** Runs the real `helmd --enable-fake` (built with `cargo build -p helmd -p helm`) on a temporary `HELM_HOME`. */
class HelmConnectionIT {
    @get:Rule
    val tmp = TemporaryFolder()

    private val repoRoot = File(System.getProperty("helm.protocolDir")).parentFile
    private val helmd = File(repoRoot, "daemon/target/debug/helmd")
    private val helm = File(repoRoot, "daemon/target/debug/helm")

    /** Passed as `--claude-bin` so the daemon never probes a real `claude` install. */
    private val fakeClaude = File(repoRoot, "daemon/crates/helm-adapters/tests/fixtures/claude_code/fake-claude.sh")

    private lateinit var home: File
    private lateinit var discovery: DaemonDiscovery
    private lateinit var scope: CoroutineScope
    private var daemon: Process? = null
    private val children = mutableListOf<Process>()

    @Before
    fun setUp() {
        for (bin in listOf(helmd, helm)) {
            assertTrue("$bin is missing; build it first: cd daemon && cargo build -p helmd -p helm", bin.canExecute())
        }
        home = tmp.newFolder("helm-home")
        discovery = DaemonDiscovery(env = { if (it == "HELM_HOME") home.path else null }, userHome = { tmp.root.path })
        scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    }

    @After
    fun tearDown() {
        scope.cancel()
        children.forEach { it.destroyForcibly().waitFor(5, TimeUnit.SECONDS) }
        daemon?.destroyForcibly()?.waitFor(5, TimeUnit.SECONDS)
    }

    private fun startDaemon(): DaemonInfo {
        val p = ProcessBuilder(helmd.path, "--enable-fake", "--claude-bin", fakeClaude.path)
            .apply { environment()["HELM_HOME"] = home.path }
            .redirectErrorStream(true)
            .redirectOutput(ProcessBuilder.Redirect.appendTo(File(tmp.root, "helmd.log")))
            .start()
        daemon = p
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10)
        while (System.nanoTime() < deadline) {
            discovery.read()?.takeIf { it.pid == p.pid() }?.let { return it }
            assertTrue("helmd exited: ${File(tmp.root, "helmd.log").readText()}", p.isAlive)
            Thread.sleep(50)
        }
        throw AssertionError("helmd did not write ${discovery.helmHome()}/daemon.json")
    }

    private fun killDaemon() {
        daemon!!.destroyForcibly().waitFor(5, TimeUnit.SECONDS)
    }

    private fun connection() = HelmConnection(scope, discovery)

    private suspend fun connected(conn: HelmConnection, pid: Long, within: Duration = 10.seconds): ConnState.Connected =
        withTimeout(within) {
            conn.state.first { it is ConnState.Connected && it.info.pid == pid } as ConnState.Connected
        }

    /** Dispatches a fake agent through a separate client, as another IDE window or the CLI would. */
    private suspend fun dispatch(prompt: String = "say hello"): String {
        val client = RpcClient(discovery.read()!!, scope)
        try {
            client.request<HelloParams, HelloResult>("session.hello", HelloParams(client = "test", protocol = 1))
            return client.request<DispatchParams, DispatchResult>(
                "task.dispatch",
                DispatchParams(prompt = prompt, cwd = tmp.root.path, provider = "fake"),
            ).agentId
        } finally {
            client.close()
        }
    }

    @Test
    fun connects_and_lists_agents(): Unit = runBlocking {
        val info = startDaemon()
        val conn = connection()
        val state = connected(conn, info.pid)
        assertTrue("the fake daemon has the hooks plugin", state.approvalsAvailable)
        assertEquals("the token is not kept in state", "", state.info.token)

        val agentId = dispatch("say hello")
        withTimeout(2.seconds) { conn.agents.first { agentId in it } }
        // Title, cwd and origin are not in the events: they come from agents.list.
        val agent = withTimeout(5.seconds) { conn.agents.first { it[agentId]?.title == "say hello" } }.getValue(agentId)
        assertEquals(tmp.root.canonicalPath, File(agent.cwd).canonicalPath)
        withTimeout(5.seconds) { conn.agents.first { it[agentId]?.state == AgentState.Running } }
    }

    @Test
    fun reconnect_resyncs_without_duplicates(): Unit = runBlocking {
        val first = startDaemon()
        val conn = connection()
        connected(conn, first.pid)
        val agentId = dispatch()
        withTimeout(2.seconds) { conn.agents.first { agentId in it } }

        val events = Collections.synchronizedList(mutableListOf<Event>())
        scope.launch { conn.events(agentId).collect { events += it } }
        // created, message.user, then fake ticks every 200 ms.
        withTimeout(5.seconds) { while (events.count { it.kind == EventKind.MessageDelta } < 2) delay(50) }

        killDaemon()
        withTimeout(5.seconds) { conn.state.first { it !is ConnState.Connected } }
        val lastBefore = synchronized(events) { events.last().seq }

        val second = startDaemon()
        assertNotEquals(first.pid, second.pid)
        connected(conn, second.pid, within = 15.seconds)

        // The restarted daemon marks the agent failed; the per-agent stream resumes after its last seq.
        withTimeout(10.seconds) { while (synchronized(events) { events.none { it.seq > lastBefore } }) delay(50) }
        val seqs = synchronized(events) { events.map { it.seq } }
        assertEquals("seqs strictly increase across the restart: $seqs", seqs.sorted().distinct(), seqs)
        val after = synchronized(events) { events.filter { it.seq > lastBefore } }
        val failed = after.single { it.kind == EventKind.State }
        assertEquals(
            AgentState.Failed,
            HelmJson.json.decodeFromJsonElement(StatePayload.serializer(), failed.payload!!).state,
        )

        // The new daemon run doesn't list the agent; it is kept once, with the state it caught up on.
        val agents = withTimeout(5.seconds) { conn.agents.first { it[agentId]?.state == AgentState.Failed } }
        assertEquals(1, agents.keys.count { it == agentId })
        assertEquals("say hello", agents.getValue(agentId).title)
    }

    @Test
    fun approval_flow_updates_state(): Unit = runBlocking {
        val info = startDaemon()
        val conn = connection()
        connected(conn, info.pid)
        val agentId = dispatch()
        withTimeout(2.seconds) { conn.agents.first { agentId in it } }

        // Synthetic token: the stored event is redacted, approvals.list is not.
        val command = "curl -H 'Authorization: Bearer test0000000000000000' https://example.invalid"
        val hook = ProcessBuilder(helm.path, "hook", "PermissionRequest")
            .apply {
                environment()["HELM_HOME"] = home.path
                environment()["HELM_AGENT_ID"] = agentId
            }
            .redirectError(ProcessBuilder.Redirect.DISCARD)
            .start()
        children += hook
        hook.outputStream.use {
            it.write(
                """{"session_id":"s1","hook_event_name":"PermissionRequest","tool_name":"Bash",
                   "tool_input":{"command":"$command"},"cwd":"/tmp"}""".toByteArray(),
            )
        }

        val approval: Approval = withTimeout(10.seconds) {
            conn.approvals.first { m -> m.values.any { it.agentId == agentId } }
        }.values.single()
        assertEquals("Bash", approval.toolName)
        withTimeout(5.seconds) { conn.agents.first { it[agentId]?.pendingApprovals == 1L } }
        // The card shows the unredacted input from approvals.list, not the redacted event payload.
        withTimeout(5.seconds) {
            conn.approvals.first {
                it[approval.approvalId]?.toolInput?.jsonObject?.get("command")?.jsonPrimitive?.content == command
            }
        }

        conn.call<ApprovalRespondParams, JsonObject>(
            "approval.respond",
            ApprovalRespondParams(approvalId = approval.approvalId, decision = ApprovalDecision.Allow),
        )
        withTimeout(5.seconds) { conn.approvals.first { approval.approvalId !in it } }
        withTimeout(5.seconds) { conn.agents.first { it[agentId]?.pendingApprovals == 0L } }

        assertTrue("hook did not exit", hook.waitFor(10, TimeUnit.SECONDS))
        val out = hook.inputStream.readBytes().decodeToString()
        assertTrue(out, out.contains("\"behavior\":\"allow\""))
    }

    @Test
    fun call_without_daemon_throws_not_connected(): Unit = runBlocking {
        val conn = connection()
        withTimeout(2.seconds) { conn.state.first { it == ConnState.Stopped } }
        try {
            conn.call<JsonObject, JsonObject>("agents.list", JsonObject(emptyMap()))
            throw AssertionError("expected NotConnected")
        } catch (_: NotConnected) {
        }
    }
}
