package dev.helm.jetbrains.ui

import dev.helm.jetbrains.rpc.ConnState
import dev.helm.jetbrains.rpc.SyncError
import dev.helm.protocol.DaemonInfo
import org.junit.Assert.assertEquals
import org.junit.Test

class StatusTextTest {
    private val running = ConnState.Connected(DaemonInfo(port = 1, token = "", pid = 1, version = "0"), true)

    @Test
    fun states() {
        assertEquals("Helm: Stopped", statusText(ConnState.Stopped, starting = false, agents = 0, approvals = 0))
        assertEquals("Helm: Starting…", statusText(ConnState.Stopped, starting = true, agents = 0, approvals = 0))
        // Connecting to a daemon the plugin didn't start (or after a lost connection): not "Starting…".
        assertEquals("Helm: Connecting…", statusText(ConnState.Connecting, starting = false, agents = 0, approvals = 0))
        assertEquals("Helm: Starting…", statusText(ConnState.Connecting, starting = true, agents = 0, approvals = 0))
        assertEquals("Helm: Running", statusText(running, starting = false, agents = 0, approvals = 0))
    }

    @Test
    fun counts() {
        assertEquals("Helm: Running · 2 agents · 0 approvals", statusText(running, false, agents = 2, approvals = 0))
        assertEquals("Helm: Running · 0 agents · 1 approval", statusText(running, false, agents = 0, approvals = 1))
        assertEquals("Helm: Running · 1 agent · 2 approvals", statusText(running, false, agents = 1, approvals = 2))
        assertEquals("Helm: Running · 1200 agents · 3 approvals", statusText(running, false, agents = 1200, approvals = 3))
    }

    @Test
    fun sync_error_tooltip() {
        assertEquals("Helm daemon", statusTooltip(null))
        assertEquals(
            "Helm is running but the plugin can't sync: Method not found (daemon 0.0.1)",
            statusTooltip(SyncError("Method not found", "0.0.1")),
        )
    }
}
