package dev.subvisor.jetbrains.rpc

import dev.subvisor.protocol.AgentKind
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.Approval
import dev.subvisor.protocol.ApprovalDecision
import dev.subvisor.protocol.ApprovalRespondParams
import dev.subvisor.protocol.DaemonInfo
import dev.subvisor.protocol.Event
import dev.subvisor.protocol.EventKind
import dev.subvisor.protocol.HookReportParams
import dev.subvisor.protocol.HookReportResult
import dev.subvisor.protocol.StatePayload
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
import kotlinx.serialization.json.JsonObjectBuilder
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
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

/** Runs the real `subvisor serve --enable-fake` (built with `cargo build -p subvisor`) on a temporary `SUBVISOR_HOME`. */
class SubvisorConnectionIT {
    @get:Rule
    val tmp = TemporaryFolder()

    private lateinit var daemon: TestDaemon
    private lateinit var scope: CoroutineScope

    @Before
    fun setUp() {
        daemon = TestDaemon(tmp)
        scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    }

    @After
    fun tearDown() {
        scope.cancel()
        daemon.close()
    }

    private fun startDaemon(): DaemonInfo = daemon.start()

    private fun killDaemon() = daemon.kill()

    private fun connection() = SubvisorConnection(scope, daemon.discovery)

    private suspend fun connected(conn: SubvisorConnection, pid: Long, within: Duration = 10.seconds) =
        TestDaemon.connected(conn, pid, within)

    private suspend fun dispatch(prompt: String = "say hello"): String = daemon.dispatch(scope, tmp.root, prompt)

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
            SubvisorJson.json.decodeFromJsonElement(StatePayload.serializer(), failed.payload!!).state,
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
        val hook = daemon.permissionRequest(agentId, "Bash", """{"command":"$command"}""")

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

    /** A discovery file whose pid now belongs to another process (here: this JVM) means Stopped, not Connecting. */
    @Test
    fun stale_discovery_pid_is_stopped(): Unit = runBlocking {
        daemon.home.resolve("daemon.json").writeText(
            """{"port":1,"token":"t","pid":${ProcessHandle.current().pid()},"version":"0"}""",
        )
        val conn = connection()
        val states = Collections.synchronizedList(mutableListOf<ConnState>())
        scope.launch { conn.state.collect { states += it } }
        conn.connectNow()
        delay(2500) // more than one discovery poll
        assertEquals(listOf<ConnState>(ConnState.Stopped), synchronized(states) { states.distinct() })
    }

    /**
     * A daemon that is running but can't be synced with (here: the token in the discovery file is wrong) is reported:
     * the error is kept for the status bar, and notified once, not on every retry. Fixed, it connects and clears.
     */
    @Test
    fun sync_error_is_reported_once_and_cleared(): Unit = runBlocking {
        val info = startDaemon()
        val file = daemon.home.resolve("daemon.json")
        val good = file.readText()
        file.writeText(good.replace(info.token, "wrong" + info.token))
        val notified = Collections.synchronizedList(mutableListOf<SyncError>())
        val conn = SubvisorConnection(scope, daemon.discovery, notifySyncError = { notified += it })

        val error = withTimeout(5.seconds) { conn.syncError.first { it != null } }!!
        assertEquals(info.version, error.daemonVersion)
        assertTrue(error.message, error.message.contains("401"))
        assertEquals(ConnState.Connecting, conn.state.value)
        withTimeout(10.seconds) { while (notified.isEmpty()) delay(50) }
        delay(3500) // at least one more failed attempt (backoff 1 s, 2 s, …)
        assertEquals(listOf(error), notified.toList())

        file.writeText(good)
        conn.connectNow()
        connected(conn, info.pid)
        assertEquals(null, conn.syncError.value)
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

    /**
     * A terminal session's Agent call and its `SubagentStart` (shapes as recorded in the daemon's
     * `fixtures/subagents/hooks-foreground.jsonl`) show up as a subagent of the session, and the unconnected list
     * is polled (empty here: no Claude process runs on this machine's fake setup).
     */
    @Test
    fun subagent_started_event_adds_placeholder(): Unit = runBlocking {
        val info = startDaemon()
        val conn = connection()
        connected(conn, info.pid)
        val client = daemon.client(scope, approvals = true)
        try {
            val session = "f7901dce-a524-496b-a302-4071fb8a77b9"
            // From the current hooks template, which passes its version (an M1-era one shows no subagents).
            fun hook(event: String, extra: JsonObjectBuilder.() -> Unit = {}) = HookReportParams(
                event = event,
                hooksTemplate = 2,
                payload = buildJsonObject {
                    put("session_id", session)
                    put("cwd", tmp.root.path)
                    put("hook_event_name", event)
                    extra()
                },
            )
            client.request<HookReportParams, HookReportResult>("hook.report", hook("SessionStart"))
            client.request<HookReportParams, HookReportResult>(
                "hook.report",
                hook("PreToolUse") {
                    put("tool_name", "Agent")
                    put("tool_use_id", "toolu_01U1UcUMKYtzJWMAaQGdujGi")
                    put(
                        "tool_input",
                        buildJsonObject {
                            put("description", "Subagent A")
                            put("prompt", "Run echo A-1, then reply: done A")
                            put("subagent_type", "general-purpose")
                            put("run_in_background", false)
                        },
                    )
                },
            )
            client.request<HookReportParams, HookReportResult>(
                "hook.report",
                hook("SubagentStart") {
                    put("agent_id", "a0225e104640e7f68")
                    put("agent_type", "general-purpose")
                },
            )
        } finally {
            client.close()
        }
        val agents = withTimeout(5.seconds) { conn.agents.first { m -> m.values.any { it.kind == AgentKind.Subagent && it.parentAgentId != null } } }
        val sub = agents.values.single { it.kind == AgentKind.Subagent }
        assertEquals("sub_a0225e104640e7f68", sub.agentId)
        assertEquals(agents.values.single { it.kind == AgentKind.Session }.agentId, sub.parentAgentId)
        assertEquals("general-purpose", sub.subagentType)
        assertEquals("Subagent A", sub.title)
        // agents.list completes it (the daemon always reports the counters).
        withTimeout(5.seconds) { conn.agents.first { it[sub.agentId]?.toolCalls != null } }
        assertTrue(conn.unconnected.value.isEmpty())
    }
}
