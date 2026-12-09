package dev.subvisor.jetbrains.settings

import dev.subvisor.protocol.Settings
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class DaemonSettingsSaverTest {
    private val appScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    @Test
    fun save_survives_page_disposal_and_reports_no_error() = runBlocking {
        val page = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val gate = CompletableDeferred<Unit>()
        val sent = CompletableDeferred<Settings>()
        val errors = mutableListOf<String>()
        // OK: apply() starts the save, then the page (and its scope) is disposed right away.
        saveDaemonTimeout(appScope, true, 45, send = { gate.await(); sent.complete(it) }, onSaved = {}, onError = { errors += it })
        page.cancel()
        gate.complete(Unit)
        val settings = withTimeout(5000) { sent.await() }
        assertEquals(45L, settings.terminalApprovalTimeoutSecs)
        assertEquals(true, settings.approvalsAvailable)
        assertTrue(errors.isEmpty())
    }

    @Test
    fun cancellation_is_not_an_error_and_value_is_capped() = runBlocking {
        val errors = mutableListOf<String>()
        saveDaemonTimeout(appScope, null, 0, send = { throw CancellationException("Job was cancelled") }, onSaved = {}, onError = { errors += it }).join()
        assertTrue(errors.isEmpty())
        val sent = CompletableDeferred<Settings>()
        saveDaemonTimeout(appScope, null, 99999, send = { sent.complete(it) }, onSaved = {}, onError = {})
        assertEquals(3600L, withTimeout(5000) { sent.await() }.terminalApprovalTimeoutSecs)
        val failures = mutableListOf<String>()
        saveDaemonTimeout(appScope, null, 5, send = { error("boom") }, onSaved = {}, onError = { failures += it }).join()
        assertEquals(listOf("boom"), failures)
    }
}
