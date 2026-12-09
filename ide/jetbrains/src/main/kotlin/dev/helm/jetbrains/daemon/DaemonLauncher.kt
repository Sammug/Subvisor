package dev.helm.jetbrains.daemon

import com.intellij.execution.configurations.GeneralCommandLine
import com.intellij.execution.configurations.PathEnvironmentVariableUtil
import com.intellij.openapi.application.EDT
import com.intellij.openapi.components.Service
import com.intellij.openapi.components.service
import com.intellij.openapi.diagnostic.logger
import com.intellij.openapi.ui.Messages
import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.rpc.DaemonDiscovery
import dev.helm.jetbrains.rpc.Discovery
import dev.helm.jetbrains.rpc.HelmConnection
import dev.helm.jetbrains.rpc.isDaemonProcess
import dev.helm.jetbrains.settings.HelmSettings
import dev.helm.protocol.AgentOrigin
import dev.helm.protocol.AgentState
import dev.helm.protocol.AgentSummary
import dev.helm.protocol.DaemonInfo
import java.io.File
import java.nio.file.Files
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** Agent states after which an agent no longer does anything. */
internal val TERMINAL_STATES = setOf(AgentState.Completed, AgentState.Failed, AgentState.Killed, AgentState.Ended)

/**
 * Starts and stops the local daemon. `helm serve` is started detached (it outlives the IDE), with stdout and stderr
 * appended to `$HELM_HOME/daemon.log`. All blocking work runs off the EDT.
 */
@Service(Service.Level.APP)
class DaemonLauncher internal constructor(
    private val scope: CoroutineScope,
    private val discovery: DaemonDiscovery,
    private val helmSetting: () -> String,
    private val findOnPath: (String) -> File?,
    private val agents: () -> Collection<AgentSummary>,
    private val confirmStop: suspend (activeAgents: Int) -> Boolean,
    private val timeout: Duration,
    /** After a successful start: wait (bounded) for the plugin's connection, so "Starting…" lasts until then. */
    private val awaitConnected: suspend () -> Unit = {},
) {
    /** Used by the platform. */
    constructor(scope: CoroutineScope) : this(
        scope = scope,
        discovery = Discovery,
        helmSetting = { HelmSettings.getInstance().helmPath },
        findOnPath = { PathEnvironmentVariableUtil.findExecutableInPathOnAnyOS(it) },
        agents = { service<HelmConnection>().agents.value.values },
        confirmStop = ::confirmOnEdt,
        timeout = START_TIMEOUT,
        awaitConnected = { service<HelmConnection>().awaitConnected(CONNECT_WAIT) },
    )

    private val _starting = MutableStateFlow(false)

    /** True from the moment [start] is called until the plugin is connected to the daemon (or the start failed). */
    val starting: StateFlow<Boolean> = _starting.asStateFlow()

    private val startLock = Mutex()

    fun logFile(): File = discovery.helmHome().resolve(LOG_NAME).toFile()

    /** The advertised daemon when its process is alive. */
    private fun running(): DaemonInfo? = discovery.read()?.takeIf { isDaemonProcess(it.pid) }

    /**
     * Starts `helm serve` unless a daemon is running, and waits up to 10 s for its discovery file.
     * The failure message names the log file.
     */
    suspend fun start(): Result<Unit> = startLock.withLock {
        withContext(Dispatchers.IO) {
            _starting.value = true
            try {
                doStart().also { if (it.isSuccess) awaitConnected() }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                LOG.warn("cannot start the daemon", e)
                Result.failure(e)
            } finally {
                _starting.value = false
            }
        }
    }

    private suspend fun doStart(): Result<Unit> {
        if (running() != null) return Result.success(Unit)
        val helm = resolve() ?: return Result.failure(IllegalStateException(HelmBundle.message("daemon.error.notFound")))
        val log = logFile()
        Files.createDirectories(log.parentFile.toPath())
        // `exec` keeps the pid of the shell for the daemon itself; the redirect appends to the log.
        val cmd = GeneralCommandLine("/bin/sh", "-c", "exec \"\$0\" serve >>\"\$1\" 2>&1", helm.path, log.path)
            .withEnvironment("HELM_HOME", discovery.helmHome().toString())
        val process = cmd.createProcess()
        process.outputStream.close() // nothing to feed it; the process itself is left running, detached.
        LOG.info("started ${helm.path} serve (pid ${process.pid()})")

        val deadline = System.nanoTime() + timeout.inWholeNanoseconds
        while (true) {
            if (running() != null) return Result.success(Unit)
            if (!process.isAlive) {
                return Result.failure(IllegalStateException(
                    HelmBundle.message("daemon.error.exited", process.exitValue(), log.path)))
            }
            if (System.nanoTime() >= deadline) break
            delay(POLL)
        }
        return Result.failure(IllegalStateException(HelmBundle.message("daemon.error.timeout", timeout.inWholeSeconds, log.path)))
    }

    /** Fire and forget for actions; [onFailure] gets the message (called on a background thread). */
    fun startInBackground(onFailure: (String) -> Unit) {
        scope.launch { start().exceptionOrNull()?.let { onFailure(it.message ?: it.toString()) } }
    }

    /**
     * Sends SIGTERM to the daemon (it shuts down gracefully). With [confirmIfAgents], asks first when any Helm-run
     * agent is not in a terminal state (stopping Helm ends those; terminal sessions keep running); declining leaves
     * the daemon running.
     */
    suspend fun stop(confirmIfAgents: Boolean) {
        val active = agents().count { it.origin == AgentOrigin.Helm && it.state !in TERMINAL_STATES }
        if (confirmIfAgents && active > 0 && !confirmStop(active)) return
        withContext(Dispatchers.IO) {
            // Never signal a pid that is not the daemon: a stale file's pid may belong to an unrelated process now.
            val handle = discovery.read()?.let { ProcessHandle.of(it.pid).orElse(null) }
                ?.takeIf { isDaemonProcess(it) } ?: return@withContext
            LOG.info("stopping the daemon (pid ${handle.pid()})")
            handle.destroy()
            // Wait for exit so the status bar does not flicker back to Running.
            val deadline = System.nanoTime() + STOP_WAIT.inWholeNanoseconds
            while (handle.isAlive && System.nanoTime() < deadline) delay(POLL)
        }
    }

    fun stopInBackground() {
        scope.launch { stop(confirmIfAgents = true) }
    }

    private fun resolve(): File? {
        val configured = helmSetting().trim()
        if (configured.isNotEmpty()) return File(configured).takeIf { it.isFile && it.canExecute() }
        return findOnPath("helm")
    }

    companion object {
        private val LOG = logger<DaemonLauncher>()
        internal const val LOG_NAME = "daemon.log"
        internal val START_TIMEOUT = 10.seconds
        private val STOP_WAIT = 5.seconds
        private val POLL = 100.milliseconds

        /** How long a start waits for the plugin's connection after the daemon is listening. */
        private val CONNECT_WAIT = 10.seconds

        private suspend fun confirmOnEdt(active: Int): Boolean = withContext(Dispatchers.EDT) {
            Messages.showYesNoDialog(
                HelmBundle.message("daemon.stop.confirm.message", active),
                HelmBundle.message("daemon.stop.confirm.title"),
                HelmBundle.message("daemon.stop.confirm.yes"),
                Messages.getCancelButton(),
                Messages.getWarningIcon(),
            ) == Messages.YES
        }
    }
}
