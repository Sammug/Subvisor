package dev.subvisor.jetbrains.rpc

import com.intellij.openapi.diagnostic.logger
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlin.time.Duration

private val LOG = logger<SubvisorConnection>()

/**
 * Runs [block], and again after each of [delays] while it fails: one try plus one per delay. True when a try
 * succeeded. Cancellation is never swallowed.
 */
internal suspend fun retryWithBackoff(delays: List<Duration>, block: suspend () -> Unit): Boolean {
    for (attempt in 0..delays.size) {
        try {
            block()
            return true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            LOG.debug("attempt ${attempt + 1} failed", e)
            if (attempt == delays.size) return false
            delay(delays[attempt])
        }
    }
    return false
}
