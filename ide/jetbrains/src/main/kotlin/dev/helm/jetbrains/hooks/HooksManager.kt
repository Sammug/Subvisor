package dev.helm.jetbrains.hooks

import com.intellij.execution.configurations.GeneralCommandLine
import com.intellij.execution.configurations.PathEnvironmentVariableUtil
import com.intellij.execution.process.CapturingProcessHandler
import com.intellij.openapi.components.Service
import com.intellij.openapi.diagnostic.logger
import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.rpc.HelmJson
import dev.helm.jetbrains.settings.HelmSettings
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

/** Output of `helm hooks status --json`. */
data class HooksStatus(
    val installed: Boolean,
    val helmPathOk: Boolean = true,
    val blockedByPolicy: String? = null,
)

/** Whether the "Terminal sessions aren't connected" hint applies: known, not installed, and installable. */
fun showTerminalHint(s: HooksStatus?): Boolean = s != null && !s.installed && s.blockedByPolicy == null

/** The `claude plugin ...` lines in a failed install's output (what `helm hooks install` asks the user to run). */
fun manualCommands(output: String): String =
    output.lines().map { it.trim() }.filter { it.startsWith("claude ") }.joinToString("\n")

/**
 * Connects or disconnects terminal Claude Code sessions by running `helm hooks install|uninstall|status`.
 * Processes run on `Dispatchers.IO`, never on the EDT. The last status is cached in [cached] so menu `update()`
 * methods never block; [refreshIfStale] refreshes it asynchronously.
 *
 * `helm hooks status` runs `claude plugin list`, so it is refreshed sparingly and once for the whole application:
 * when the Helm tool window is shown ([SHOWN_MAX_AGE]), when the Helm menu opens ([MENU_MAX_AGE]), and after
 * install/uninstall (always). Never on a timer.
 */
@Service(Service.Level.APP)
class HooksManager internal constructor(
    private val scope: CoroutineScope,
    private val helmdSetting: () -> String,
    private val findOnPath: (String) -> File?,
    private val timeout: Duration,
) {
    /** Used by the platform. */
    constructor(scope: CoroutineScope) : this(
        scope = scope,
        helmdSetting = { HelmSettings.getInstance().helmdPath },
        findOnPath = { PathEnvironmentVariableUtil.findExecutableInPathOnAnyOS(it) },
        timeout = INSTALL_TIMEOUT,
    )

    private val _cached = MutableStateFlow<HooksStatus?>(null)

    /** The last [status] result; null until known, or when `helm` is missing. */
    val cached: StateFlow<HooksStatus?> = _cached.asStateFlow()

    @Volatile
    private var lastRefresh = 0L

    @Volatile
    private var refreshing = false

    /** `helm hooks status --json`, or null when `helm` is missing or its output can't be read. */
    suspend fun status(): HooksStatus? {
        lastRefresh = System.nanoTime()
        val r = run(listOf("status", "--json"), STATUS_TIMEOUT) ?: return setCached(null)
        if (r.exitCode != 0) return setCached(null)
        val parsed = try {
            HelmJson.json.parseToJsonElement(r.stdout.trim()).jsonObject.let { o ->
                // Hand-parsed: a @Serializable class here would add a deprecated GeneratedSerializer call.
                HooksStatus(
                    installed = o["installed"]?.jsonPrimitive?.boolean ?: false,
                    helmPathOk = o["helmPathOk"]?.jsonPrimitive?.boolean ?: true,
                    blockedByPolicy = o["blockedByPolicy"]?.takeIf { it !is JsonNull }?.jsonPrimitive?.content,
                )
            }
        } catch (e: Exception) {
            LOG.warn("unreadable `helm hooks status` output: ${r.stdout.take(200)}", e)
            null
        }
        return setCached(parsed)
    }

    private fun setCached(s: HooksStatus?): HooksStatus? {
        _cached.value = s
        return s
    }

    /** Stdout on success; on failure an exception whose message is what `helm` printed (incl. manual commands). */
    suspend fun install(): Result<String> = mutate("install")

    suspend fun uninstall(): Result<String> = mutate("uninstall")

    private suspend fun mutate(sub: String): Result<String> {
        val r = run(listOf(sub), timeout)
            ?: return Result.failure(IllegalStateException(HelmBundle.message("hooks.error.noHelm")))
        val result = when {
            r.timedOut -> Result.failure(IllegalStateException(HelmBundle.message("hooks.error.timeout", timeout.inWholeSeconds)))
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
        val helm = resolve() ?: return@withContext null
        try {
            val out = CapturingProcessHandler(GeneralCommandLine(listOf(helm.path) + "hooks" + args))
                .runProcess(limit.inWholeMilliseconds.toInt(), true)
            Out(out.exitCode, out.stdout, out.stderr, out.isTimeout)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            LOG.warn("cannot run helm", e)
            Out(-1, "", e.message ?: e.toString(), false)
        }
    }

    /** `helm` next to the configured `helmd`, else on `PATH`, else next to a `helmd` found on `PATH`. */
    private fun resolve(): File? {
        fun sibling(helmd: File) = File(helmd.absoluteFile.parentFile, "helm").takeIf { it.isFile && it.canExecute() }
        val configured = helmdSetting().trim()
        if (configured.isNotEmpty()) sibling(File(configured))?.let { return it }
        return findOnPath("helm") ?: findOnPath("helmd")?.let(::sibling)
    }

    companion object {
        private val LOG = logger<HooksManager>()
        internal val INSTALL_TIMEOUT = 60.seconds
        private val STATUS_TIMEOUT = 20.seconds

        /** Max age of [cached] when the Helm menu opens. */
        val MENU_MAX_AGE = 5.minutes

        /** Max age of [cached] when the Helm tool window is shown (also its first creation). */
        val SHOWN_MAX_AGE = 30.seconds
    }
}
