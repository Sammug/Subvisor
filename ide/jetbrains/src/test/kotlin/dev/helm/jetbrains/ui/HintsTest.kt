package dev.helm.jetbrains.ui

import dev.helm.jetbrains.approvals.originHint
import dev.helm.jetbrains.rpc.ConnState
import dev.helm.jetbrains.toolwindow.approvalsBannerText
import dev.helm.protocol.AgentOrigin
import dev.helm.protocol.DaemonInfo
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** Copy that says how approvals behave (spec §4: never differently for the two kinds of agent without saying so). */
class HintsTest {
    private val info = DaemonInfo(port = 1, token = "", pid = 1, version = "0")

    @Test
    fun approvals_unavailable_banner_only_when_connected_without_approvals() {
        assertEquals(
            "Approvals unavailable on this machine — Helm-run agents can't ask for permission; actions that need approval are refused.",
            approvalsBannerText(ConnState.Connected(info, approvalsAvailable = false)),
        )
        assertNull(approvalsBannerText(ConnState.Connected(info, approvalsAvailable = true)))
        assertNull(approvalsBannerText(ConnState.Connecting))
        assertNull(approvalsBannerText(ConnState.Stopped))
    }

    @Test
    fun card_origin_hint() {
        assertEquals("The agent waits for your answer.", originHint(AgentOrigin.Helm, 30))
        assertEquals("The terminal prompt appears after 30 s if you don't answer here.", originHint(AgentOrigin.Terminal, 30))
        assertEquals("The terminal prompt appears after 3600 s if you don't answer here.", originHint(AgentOrigin.Terminal, 3600))
        assertEquals("The terminal prompt appears if you don't answer here.", originHint(AgentOrigin.Terminal, null))
        assertEquals("The terminal prompt is showing: answer there.", originHint(AgentOrigin.Terminal, 0))
    }
}
