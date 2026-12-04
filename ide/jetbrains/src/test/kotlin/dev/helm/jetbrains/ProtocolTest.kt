package dev.helm.jetbrains

import dev.helm.jetbrains.rpc.HelmJson
import dev.helm.protocol.AgentOrigin
import dev.helm.protocol.AgentSummary
import dev.helm.protocol.AgentsListResult
import dev.helm.protocol.Approval
import dev.helm.protocol.ApprovalRequestedPayload
import dev.helm.protocol.ApprovalResolvedPayload
import dev.helm.protocol.ApprovalsListResult
import dev.helm.protocol.Diagnostic
import dev.helm.protocol.DispatchContext
import dev.helm.protocol.DispatchParams
import dev.helm.protocol.Event
import dev.helm.protocol.ErrorPayload
import dev.helm.protocol.EventKind
import dev.helm.protocol.MessagePayload
import dev.helm.protocol.Selection
import dev.helm.protocol.SessionEndedPayload
import dev.helm.protocol.SessionStartedPayload
import dev.helm.protocol.StatePayload
import dev.helm.protocol.TextDeltaPayload
import dev.helm.protocol.ToolCallPayload
import dev.helm.protocol.ToolResultPayload
import dev.helm.protocol.TurnCompletedPayload
import dev.helm.protocol.Usage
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
    private val fixtures = File(System.getProperty("helm.protocolDir"), "fixtures")

    /** Same fixture-to-type mapping as daemon/crates/helm-protocol/tests/protocol.rs. */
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
            HelmJson.json.decodeFromJsonElement(serializer, raw)
        } catch (e: Exception) {
            return fail("$what does not decode: ${e.message}")
        }
        // JsonObject equality is map equality, so key order is ignored.
        assertEquals("$what did not round-trip", raw, HelmJson.json.encodeToJsonElement(serializer, decoded))
    }

    @Test
    fun fixturesRoundTrip() {
        val files = fixtures.listFiles { f -> f.name.endsWith(".json") }.orEmpty().sortedBy { it.name }
        assertTrue("no fixtures in $fixtures", files.isNotEmpty())
        for (file in files) {
            val serializer = serializerFor(file.name)
                ?: return fail("${file.name}: no generated type mapped to this fixture")
            val raw = HelmJson.json.parseToJsonElement(file.readText())
            assertRoundTrips(file.name, serializer, raw)
            if (serializer == Event.serializer()) {
                val event = HelmJson.json.decodeFromJsonElement(Event.serializer(), raw)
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
        val list = HelmJson.json.decodeFromString(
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
                    origin = AgentOrigin.Helm,
                    requestedAt = "2026-12-04T10:00:00Z",
                ),
            ),
        )
        assertEquals("ap_1", approvals.approvals.single().approvalId)
    }

    /** Payloads from older or newer daemons must not break decoding. */
    @Test
    fun decodesLeniently() {
        val event = HelmJson.json.decodeFromString(
            Event.serializer(),
            """
            {"v":1,"seq":1,"ts":"2026-11-26T09:14:00Z","agentId":"ag_1","provider":"claude-code",
             "kind":"session.started","futureField":true,
             "payload":{"sessionId":"s","cwd":"/r","tools":[],"origin":"somewhereNew","futureField":1}}
            """.trimIndent(),
        )
        assertEquals(EventKind.SessionStarted, event.kind)
        val payload = HelmJson.json.decodeFromJsonElement(SessionStartedPayload.serializer(), event.payload!!)
        assertNull("unknown enum values on optional fields decode as absent", payload.origin)

        // Absent optional fields are not written back as nulls.
        val encoded: JsonElement = HelmJson.json.encodeToJsonElement(SessionStartedPayload.serializer(), payload)
        assertEquals(setOf("sessionId", "cwd", "tools"), encoded.jsonObject.keys)
    }
}
