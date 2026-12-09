package dev.subvisor.jetbrains

import dev.subvisor.jetbrains.rpc.SubvisorJson
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentSummary
import dev.subvisor.protocol.AgentsListResult
import dev.subvisor.protocol.Approval
import dev.subvisor.protocol.ApprovalRequestedPayload
import dev.subvisor.protocol.ApprovalResolvedPayload
import dev.subvisor.protocol.ApprovalsListResult
import dev.subvisor.protocol.Diagnostic
import dev.subvisor.protocol.DispatchContext
import dev.subvisor.protocol.DispatchParams
import dev.subvisor.protocol.Event
import dev.subvisor.protocol.ErrorPayload
import dev.subvisor.protocol.EventKind
import dev.subvisor.protocol.MessagePayload
import dev.subvisor.protocol.Selection
import dev.subvisor.protocol.SessionEndedPayload
import dev.subvisor.protocol.SessionStartedPayload
import dev.subvisor.protocol.StatePayload
import dev.subvisor.protocol.TextDeltaPayload
import dev.subvisor.protocol.ToolCallPayload
import dev.subvisor.protocol.ToolResultPayload
import dev.subvisor.protocol.TurnCompletedPayload
import dev.subvisor.protocol.Usage
import kotlinx.serialization.KSerializer
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.File

class ProtocolTest {
    private val fixtures = File(System.getProperty("subvisor.protocolDir"), "fixtures")

    /** Same fixture-to-type mapping as daemon/crates/subvisor-protocol/tests/protocol.rs. */
    private fun serializerFor(name: String): KSerializer<*>? = when {
        name.startsWith("event.") -> Event.serializer()
        name == "agents.list.result.json" -> AgentsListResult.serializer()
        name == "payload.approval.requested.json" -> ApprovalRequestedPayload.serializer()
        else -> null
    }

    /** Typed payload per event kind (same mapping as the Rust test). Kinds without one fail the test. */
    private fun payloadSerializerFor(kind: EventKind): KSerializer<*>? = when (kind) {
        EventKind.SessionStarted -> SessionStartedPayload.serializer()
        EventKind.MessageDelta, EventKind.ReasoningDelta -> TextDeltaPayload.serializer()
        EventKind.ToolCallRequested -> ToolCallPayload.serializer()
        EventKind.ToolCallCompleted -> ToolResultPayload.serializer()
        EventKind.State -> StatePayload.serializer()
        EventKind.Error -> ErrorPayload.serializer()
        EventKind.ApprovalRequested -> ApprovalRequestedPayload.serializer()
        EventKind.ApprovalResolved -> ApprovalResolvedPayload.serializer()
        EventKind.MessageUser, EventKind.MessageInjected -> MessagePayload.serializer()
        EventKind.TurnCompleted -> TurnCompletedPayload.serializer()
        EventKind.SessionEnded -> SessionEndedPayload.serializer()
        else -> null
    }

    @Suppress("UNCHECKED_CAST")
    private fun assertRoundTrips(what: String, serializer: KSerializer<*>, raw: JsonElement) {
        serializer as KSerializer<Any>
        val decoded = try {
            SubvisorJson.json.decodeFromJsonElement(serializer, raw)
        } catch (e: Exception) {
            return fail("$what does not decode: ${e.message}")
        }
        // JsonObject equality is map equality, so key order is ignored.
        assertEquals("$what did not round-trip", raw, SubvisorJson.json.encodeToJsonElement(serializer, decoded))
    }

    @Test
    fun fixturesRoundTrip() {
        val files = fixtures.listFiles { f -> f.name.endsWith(".json") }.orEmpty().sortedBy { it.name }
        assertTrue("no fixtures in $fixtures", files.isNotEmpty())
        for (file in files) {
            val serializer = serializerFor(file.name)
                ?: return fail("${file.name}: no generated type mapped to this fixture")
            val raw = SubvisorJson.json.parseToJsonElement(file.readText())
            assertRoundTrips(file.name, serializer, raw)
            if (serializer == Event.serializer()) {
                val event = SubvisorJson.json.decodeFromJsonElement(Event.serializer(), raw)
                val payloadSerializer = payloadSerializerFor(event.kind)
                    ?: return fail("${file.name}: no typed payload mapped for ${event.kind}")
                val payload = event.payload ?: return fail("${file.name}: event has no payload")
                assertRoundTrips("${file.name} payload", payloadSerializer, payload)
            }
        }
    }

    /** One Kotlin type per Rust type: nested fields use the shared types, not structural copies. */
    @Test
    fun nestedFieldsUseTheSharedTypes() {
        val list = SubvisorJson.json.decodeFromString(
            AgentsListResult.serializer(),
            File(fixtures, "agents.list.result.json").readText(),
        )
        val agents: List<AgentSummary> = list.agents
        val usage: Usage? = agents.first().usage
        assertEquals(0.5, usage?.usd)

        val params = DispatchParams(
            prompt = "p",
            cwd = "/r",
            context = DispatchContext(
                file = "a.kt",
                selection = Selection(startLine = 1, endLine = 2, text = "x"),
                diagnostics = listOf(Diagnostic(severity = "error", line = 1, message = "m")),
            ),
        )
        assertEquals("a.kt", params.context?.file)

        val approvals = ApprovalsListResult(
            approvals = listOf(
                Approval(
                    approvalId = "ap_1",
                    agentId = "ag_1",
                    toolName = "Bash",
                    toolInput = JsonObject(mapOf("command" to JsonPrimitive("ls"))),
                    origin = AgentOrigin.Subvisor,
                    requestedAt = "2026-12-04T10:00:00Z",
                ),
            ),
        )
        assertEquals("ap_1", approvals.approvals.single().approvalId)
    }

    /** Payloads from older or newer daemons must not break decoding. */
    @Test
    fun decodesLeniently() {
        val event = SubvisorJson.json.decodeFromString(
            Event.serializer(),
            """
            {"v":1,"seq":1,"ts":"2026-11-26T09:14:00Z","agentId":"ag_1","provider":"claude-code",
             "kind":"session.started","futureField":true,
             "payload":{"sessionId":"s","cwd":"/r","tools":[],"origin":"somewhereNew","futureField":1}}
            """.trimIndent(),
        )
        assertEquals(EventKind.SessionStarted, event.kind)
        val payload = SubvisorJson.json.decodeFromJsonElement(SessionStartedPayload.serializer(), event.payload!!)
        assertNull("unknown enum values on optional fields decode as absent", payload.origin)

        // Absent optional fields are not written back as nulls.
        val encoded: JsonElement = SubvisorJson.json.encodeToJsonElement(SessionStartedPayload.serializer(), payload)
        assertEquals(setOf("sessionId", "cwd", "tools"), encoded.jsonObject.keys)
    }
}
