package dev.subvisor.jetbrains.hooks

import com.intellij.execution.configurations.GeneralCommandLine
import com.intellij.execution.configurations.PathEnvironmentVariableUtil
import com.intellij.execution.process.CapturingProcessHandler
import com.intellij.openapi.components.Service
import com.intellij.openapi.diagnostic.logger
import dev.subvisor.jetbrains.SubvisorBundle
import dev.subvisor.jetbrains.rpc.SubvisorJson
import dev.subvisor.jetbrains.settings.SubvisorSettings
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import java.io.File
import kotlin.time.Duration
import kotlin.time.Duration.Companion.minutes
import kotlin.time.Duration.Companion.seconds

/** Output of `subvisor hooks status --json`. */
data class HooksStatus(
    val installed: Boolean,
    val subvisorPathOk: Boolean = true,
    val blockedByPolicy: String? = null,
)

/** Whether the "Terminal sessions aren't connected" hint applies: known, not installed, and installable. */
fun showTerminalHint(s: HooksStatus?): Boolean = s != null && !s.installed && s.blockedByPolicy == null

/** The `claude plugin ...` lines in a failed install's output (what `subvisor hooks install` asks the user to run). */
fun manualCommands(output: String): String =
    output.lines().map { it.trim() }.filter { it.startsWith("claude ") }.joinToString("\n")

/**
 * Connects or disconnects terminal Claude Code sessions by running `subvisor hooks install|uninstall|status`.
 * Processes run on `Dispatchers.IO`, never on the EDT. The last status is cached in [cached] so menu `update()`
 * methods never block; [refreshIfStale] refreshes it asynchronously.
 *
 * `subvisor hooks status` runs `claude plugin list`, so it is refreshed sparingly and once for the whole application:
 * when the Subvisor tool window is shown ([SHOWN_MAX_AGE]), when the Subvisor menu opens ([MENU_MAX_AGE]), and after
 * install/uninstall (always). Never on a timer.
 */
@Service(Service.Level.APP)
class HooksManager internal constructor(
    private val scope: CoroutineScope,
    private val subvisorSetting: () -> String,
    private val findOnPath: (String) -> File?,
    private val timeout: Duration,
) {
    /** Used by the platform. */
    constructor(scope: CoroutineScope) : this(
        scope = scope,
        subvisorSetting = { SubvisorSettings.getInstance().subvisorPath },
        findOnPath = { PathEnvironmentVariableUtil.findExecutableInPathOnAnyOS(it) },
        timeout = INSTALL_TIMEOUT,
    )

    private val _cached = MutableStateFlow<HooksStatus?>(null)

    /** The last [status] result; null until known, or when `subvisor` is missing. */
    val cached: StateFlow<HooksStatus?> = _cached.asStateFlow()

    @Volatile
    private var lastRefresh = 0L

    @Volatile
    private var refreshing = false

    /** `subvisor hooks status --json`, or null when `subvisor` is missing or its output can't be read. */
    suspend fun status(): HooksStatus? {
        lastRefresh = System.nanoTime()
        val r = run(listOf("status", "--json"), STATUS_TIMEOUT) ?: return setCached(null)
        if (r.exitCode != 0) return setCached(null)
        val parsed = try {
            SubvisorJson.json.parseToJsonElement(r.stdout.trim()).jsonObject.let { o ->
                // Hand-parsed: a @Serializable class here would add a deprecated GeneratedSerializer call.
                HooksStatus(
                    installed = o["installed"]?.jsonPrimitive?.boolean ?: false,
                    subvisorPathOk = o["subvisorPathOk"]?.jsonPrimitive?.boolean ?: true,
                    blockedByPolicy = o["blockedByPolicy"]?.takeIf { it !is JsonNull }?.jsonPrimitive?.content,
                )
            }
        } catch (e: Exception) {
            LOG.warn("unreadable `subvisor hooks status` output: ${r.stdout.take(200)}", e)
            null
        }
        return setCached(parsed)
    }

    private fun setCached(s: HooksStatus?): HooksStatus? {
        _cached.value = s
        return s
    }

    /** Stdout on success; on failure an exception whose message is what `subvisor` printed (incl. manual commands). */
    suspend fun install(): Result<String> = mutate("install")

    suspend fun uninstall(): Result<String> = mutate("uninstall")

    private suspend fun mutate(sub: String): Result<String> {
        val r = run(listOf(sub), timeout)
            ?: return Result.failure(IllegalStateException(SubvisorBundle.message("hooks.error.noSubvisor")))
        val result = when {
            r.timedOut -> Result.failure(IllegalStateException(SubvisorBundle.message("hooks.error.timeout", timeout.inWholeSeconds)))
            r.exitCode == 0 -> Result.success(r.stdout.trim())
            else -> Result.failure(IllegalStateException(listOf(r.stderr, r.stdout).filter { it.isNotBlank() }.joinToString("\n") { it.trim() }))
        }
        status() // keep the menu and the empty state current
        return result
    }

    /**
     * Refreshes [cached] in the background unless a refresh is running or one started within [maxAge]. Cheap; safe
     * from `update()`.
     */
    fun refreshIfStale(maxAge: Duration = MENU_MAX_AGE) {
        val now = System.nanoTime()
        if (refreshing || (lastRefresh != 0L && now - lastRefresh < maxAge.inWholeNanoseconds)) return
        refreshing = true
        lastRefresh = now
        scope.launch {
            try {
                status()
            } finally {
                refreshing = false
            }
        }
    }

    /** Runs [block] on the service scope (for actions). */
    fun launch(block: suspend () -> Unit) {
        scope.launch { block() }
    }

    private class Out(val exitCode: Int, val stdout: String, val stderr: String, val timedOut: Boolean)

    private suspend fun run(args: List<String>, limit: Duration): Out? = withContext(Dispatchers.IO) {
        val subvisor = resolve() ?: return@withContext null
        try {
            val out = CapturingProcessHandler(GeneralCommandLine(listOf(subvisor.path) + "hooks" + args))
                .runProcess(limit.inWholeMilliseconds.toInt(), true)
            Out(out.exitCode, out.stdout, out.stderr, out.isTimeout)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            LOG.warn("cannot run subvisor", e)
            Out(-1, "", e.message ?: e.toString(), false)
        }
    }

    /** The configured `subvisor`, else `subvisor` on `PATH`. */
    private fun resolve(): File? {
        val configured = subvisorSetting().trim()
        if (configured.isNotEmpty()) File(configured).takeIf { it.isFile && it.canExecute() }?.let { return it }
        return findOnPath("subvisor")
    }

    companion object {
        private val LOG = logger<HooksManager>()
        internal val INSTALL_TIMEOUT = 60.seconds
        private val STATUS_TIMEOUT = 20.seconds

        /** Max age of [cached] when the Subvisor menu opens. */
        val MENU_MAX_AGE = 5.minutes

        /** Max age of [cached] when the Subvisor tool window is shown (also its first creation). */
        val SHOWN_MAX_AGE = 30.seconds
    }
}
