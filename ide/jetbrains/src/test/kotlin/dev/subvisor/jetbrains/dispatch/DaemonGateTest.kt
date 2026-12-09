package dev.subvisor.jetbrains.dispatch

import dev.subvisor.jetbrains.rpc.ConnState
import dev.subvisor.protocol.DaemonInfo
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Test
import kotlin.time.Duration.Companion.milliseconds

/** "Subvisor isn't running — start it now?" before *Send to Subvisor…* goes on (PLAN.md §3.4). */
class DaemonGateTest {
    private val connected = ConnState.Connected(DaemonInfo(pid = 1, port = 2, token = "", version = "0"), approvalsAvailable = true)
    private val state = MutableStateFlow<ConnState>(ConnState.Stopped)
    private var asked = 0
    private var started = 0
    private var starting = false

    private fun gate(answer: Boolean, start: () -> Result<Unit> = { state.value = connected; Result.success(Unit) }) = DaemonGate(
        state = state,
        starting = { starting },
        askStart = { asked++; answer },
        start = { started++; start() },
        connectNow = {},
        connectTimeout = 200.milliseconds,
    )

    @Test
    fun connected_goes_on_without_asking() = runBlocking {
        state.value = connected
        assertEquals(DaemonGate.Outcome.Connected, gate(answer = false).ensureConnected())
        assertEquals(0, asked)
        assertEquals(0, started)
    }

    @Test
    fun stopped_asks_then_starts_and_waits_for_the_connection() = runBlocking {
        assertEquals(DaemonGate.Outcome.Connected, gate(answer = true).ensureConnected())
        assertEquals(1, asked)
        assertEquals(1, started)
    }

    @Test
    fun declined_does_not_start() = runBlocking {
        assertEquals(DaemonGate.Outcome.Declined, gate(answer = false).ensureConnected())
        assertEquals(0, started)
    }

    @Test
    fun start_failure_is_reported() = runBlocking {
        val outcome = gate(answer = true, start = { Result.failure(IllegalStateException("Could not find subvisor")) }).ensureConnected()
        assertEquals(DaemonGate.Outcome.StartFailed("Could not find subvisor"), outcome)
    }

    @Test
    fun already_starting_waits_without_asking() = runBlocking {
        starting = true
        assertEquals(DaemonGate.Outcome.Connected, gate(answer = false).ensureConnected())
        assertEquals(0, asked)
    }

    @Test
    fun no_connection_in_time() = runBlocking {
        state.value = ConnState.Connecting
        assertEquals(DaemonGate.Outcome.TimedOut, gate(answer = true).ensureConnected())
        assertEquals(0, asked)
        assertEquals(0, started)
    }
}
