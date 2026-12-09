package dev.subvisor.jetbrains.rpc

import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.IOException
import kotlin.time.Duration.Companion.milliseconds

class RetryTest {
    private val delays = listOf(1.milliseconds, 2.milliseconds, 4.milliseconds)

    @Test
    fun retries_a_failed_upgrade_with_backoff(): Unit = runBlocking {
        var calls = 0
        assertTrue(retryWithBackoff(delays) { if (++calls < 3) throw IOException("approvals.list failed") })
        assertEquals(3, calls)
    }

    @Test
    fun gives_up_after_the_last_delay(): Unit = runBlocking {
        var calls = 0
        assertFalse(retryWithBackoff(delays) { calls++; throw IOException("down") })
        assertEquals("one try plus one per delay", 4, calls)
    }
}
