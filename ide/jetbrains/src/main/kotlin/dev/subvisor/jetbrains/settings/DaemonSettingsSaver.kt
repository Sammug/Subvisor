package dev.subvisor.jetbrains.settings

import com.intellij.openapi.components.Service
import dev.subvisor.protocol.Settings
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/** Application-level scope for work that must outlive a settings page (injected by the platform). */
@Service(Service.Level.APP)
class SubvisorAppScope(val cs: CoroutineScope)

/**
 * Sends the daemon's approval timeout (`settings.set`; `approvalsAvailable` goes back as read). Run it on an
 * application scope, not the page's: OK disposes the page right after `apply()`. Cancellation is never reported.
 */
internal fun saveDaemonTimeout(
    scope: CoroutineScope,
    approvalsAvailable: Boolean?,
    secs: Int,
    send: suspend (Settings) -> Unit,
    onSaved: () -> Unit,
    onError: (String) -> Unit,
): Job = scope.launch {
    try {
        send(Settings(approvalsAvailable, secs.coerceIn(0, MAX_TIMEOUT).toLong()))
        onSaved()
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        onError(e.message ?: e.toString())
    }
}

internal const val MAX_TIMEOUT = 3600
