package dev.subvisor.jetbrains.dispatch

import com.intellij.analysis.problemsView.Problem
import com.intellij.analysis.problemsView.toolWindow.ProblemNode
import com.intellij.notification.NotificationGroupManager
import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnAction
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.actionSystem.CommonDataKeys
import com.intellij.openapi.actionSystem.PlatformCoreDataKeys
import com.intellij.openapi.application.EDT
import com.intellij.openapi.application.ModalityState
import com.intellij.openapi.application.asContextElement
import com.intellij.openapi.application.readAction
import com.intellij.openapi.components.service
import com.intellij.openapi.diagnostic.ControlFlowException
import com.intellij.openapi.diagnostic.logger
import com.intellij.openapi.editor.Editor
import com.intellij.openapi.project.DumbAware
import com.intellij.openapi.project.Project
import com.intellij.openapi.ui.Messages
import com.intellij.openapi.util.text.StringUtil
import com.intellij.openapi.vfs.VirtualFile
import dev.subvisor.jetbrains.SubvisorBundle
import dev.subvisor.jetbrains.daemon.DaemonLauncher
import dev.subvisor.jetbrains.rpc.ConnState
import dev.subvisor.jetbrains.rpc.SubvisorConnection
import dev.subvisor.jetbrains.rpc.RpcException
import dev.subvisor.jetbrains.rpc.RpcTimeout
import dev.subvisor.jetbrains.rpc.call
import dev.subvisor.jetbrains.settings.SubvisorSettings
import dev.subvisor.jetbrains.toolwindow.AgentActions
import dev.subvisor.jetbrains.toolwindow.SubvisorProjectScope
import dev.subvisor.jetbrains.toolwindow.realPath
import dev.subvisor.jetbrains.toolwindow.showAgent
import dev.subvisor.jetbrains.ui.notifyStartFailed
import dev.subvisor.protocol.DispatchParams
import dev.subvisor.protocol.DispatchResult
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * *Send to Subvisor…* (editor, Project view and Problems view popups): starts a Claude Code agent in the project's base
 * directory with the IDE context ([ContextCollector]). When Subvisor is stopped it first offers to start it.
 */
class SendToSubvisorAction : AnAction(), DumbAware {
    override fun getActionUpdateThread(): ActionUpdateThread = ActionUpdateThread.BGT

    override fun update(e: AnActionEvent) {
        val project = e.project
        e.presentation.isEnabledAndVisible = project != null && !project.isDefault && project.basePath != null
    }

    override fun actionPerformed(e: AnActionEvent) {
        val project = e.project ?: return
        val problem = (e.getData(PlatformCoreDataKeys.SELECTED_ITEM) as? ProblemNode)?.problem
        val editor = e.getData(CommonDataKeys.EDITOR)
        val file = e.getData(CommonDataKeys.VIRTUAL_FILE)
        // The agent reads the file from disk. Best effort: a file that can't be saved is sent as it is on disk.
        try {
            ContextCollector.saveTarget(editor, file, problem)
        } catch (ex: Exception) {
            if (ex is ControlFlowException) throw ex
            LOG.warn("cannot save the file before Send to Subvisor", ex)
        }
        sendToSubvisor(project, editor, file, problem)
    }
}

private val LOG = logger<SendToSubvisorAction>()

/** `task.dispatch` can create a git worktree first. */
private val DISPATCH_TIMEOUT = 60.seconds

/**
 * Collect the context, start Subvisor if needed, ask for the instruction, dispatch, show the new agent. The context is
 * taken first: the selection and the diagnostics are what the developer saw when choosing *Send to Subvisor…*, not what
 * the editor shows after the "start Subvisor?" question.
 */
private fun sendToSubvisor(project: Project, editor: Editor?, file: VirtualFile?, problem: Problem?) {
    val connection = service<SubvisorConnection>()
    val launcher = service<DaemonLauncher>()
    val base = project.basePath ?: return
    project.service<SubvisorProjectScope>().cs.launch {
        val context = readAction { if (project.isDisposed) null else ContextCollector.collect(project, editor, file, problem, cwd = base) }
            ?: return@launch
        val gate = DaemonGate(
            state = connection.state,
            starting = { launcher.starting.value },
            askStart = { onEdt(project) { askStart(project) } == true },
            start = { launcher.start() },
            connectNow = connection::connectNow,
        )
        when (val outcome = gate.ensureConnected()) {
            DaemonGate.Outcome.Connected -> {}
            DaemonGate.Outcome.Declined -> return@launch
            is DaemonGate.Outcome.StartFailed -> return@launch notifyStartFailed(project, outcome.message)
            DaemonGate.Outcome.TimedOut -> return@launch notifyFailed(project, SubvisorBundle.message("dispatch.notConnected"))
        }
        val roots = withContext(Dispatchers.IO) {
            SubvisorGitInfo.repoRoot(project)?.let { setOfNotNull(it, realPath(it)) }.orEmpty()
        }
        val worktree = worktreeDefault(connection.agents.value.values, roots)

        val input = onEdt(project) {
            val dialog = DispatchDialog(project, SubvisorSettings.getInstance().defaultModel, worktree, contextSummary(context))
            if (dialog.showAndGet()) dialog.input() else null
        } ?: return@launch

        val flow = DispatchFlow(
            call = { p -> connection.call<DispatchParams, DispatchResult>("task.dispatch", p, DISPATCH_TIMEOUT) },
            askRunWithoutWorktree = { onEdt(project) { askRunWithoutWorktree(project) } == true },
        )
        val params = DispatchParams(
            context = context,
            cwd = base,
            model = input.model,
            prompt = input.instruction,
            worktree = input.worktree,
        )
        val result = try {
            flow.dispatch(params)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            LOG.info("task.dispatch failed: ${e.message}")
            notifyDispatchFailure(project, dispatchFailure(e))
            null
        } ?: return@launch
        onEdt(project) { showAgent(project, result.agentId) }
    }
}

/** [block] on the EDT once no modal dialog is showing; null when the project is gone by then. */
private suspend fun <T> onEdt(project: Project, block: () -> T): T? =
    withContext(Dispatchers.EDT + ModalityState.nonModal().asContextElement()) {
        if (project.isDisposed) null else block()
    }

private fun askStart(project: Project): Boolean = Messages.showYesNoDialog(
    project,
    SubvisorBundle.message("dispatch.start.message"),
    SubvisorBundle.message("dispatch.title"),
    SubvisorBundle.message("dispatch.start.yes"),
    Messages.getCancelButton(),
    Messages.getQuestionIcon(),
) == Messages.YES

private fun askRunWithoutWorktree(project: Project): Boolean = Messages.showYesNoDialog(
    project,
    SubvisorBundle.message("dispatch.notARepo.message"),
    SubvisorBundle.message("dispatch.title"),
    SubvisorBundle.message("dispatch.notARepo.yes"),
    Messages.getCancelButton(),
    Messages.getWarningIcon(),
) == Messages.YES

private fun notifyFailed(project: Project, reason: String) = notifyDispatchFailure(project, DispatchFailure(reason, error = true))

private fun notifyDispatchFailure(project: Project, f: DispatchFailure) {
    NotificationGroupManager.getInstance().getNotificationGroup("Subvisor")
        .createNotification(
            SubvisorBundle.message(if (f.error) "dispatch.failed.title" else "dispatch.title"),
            StringUtil.escapeXmlEntities(f.message),
            if (f.error) NotificationType.ERROR else NotificationType.INFORMATION,
        )
        .notify(project)
}

/** What to tell the developer when `task.dispatch` threw; [error] false when it may well have worked. */
internal data class DispatchFailure(val message: String, val error: Boolean)

/**
 * No reply within the timeout doesn't mean the dispatch failed (creating a worktree can be slow): say so, and don't
 * invite a retry, which would start a second agent.
 */
internal fun dispatchFailure(e: Throwable): DispatchFailure =
    if (e is RpcTimeout) DispatchFailure(SubvisorBundle.message("dispatch.timeout"), error = false)
    else DispatchFailure(AgentActions.describe(e), error = true)

/**
 * Makes sure Subvisor is connected before dispatching (PLAN.md §3.4): when it is stopped, asks "Subvisor isn't running —
 * start it now?" (unless a start is already under way), starts it, and waits for the connection.
 */
internal class DaemonGate(
    private val state: StateFlow<ConnState>,
    private val starting: () -> Boolean,
    private val askStart: suspend () -> Boolean,
    private val start: suspend () -> Result<Unit>,
    private val connectNow: () -> Unit,
    private val connectTimeout: Duration = CONNECT_TIMEOUT,
) {
    sealed interface Outcome {
        data object Connected : Outcome
        data object Declined : Outcome
        data class StartFailed(val message: String) : Outcome
        data object TimedOut : Outcome
    }

    suspend fun ensureConnected(): Outcome {
        if (state.value is ConnState.Connected) return Outcome.Connected
        if (state.value is ConnState.Stopped) {
            if (!starting() && !askStart()) return Outcome.Declined
            start().exceptionOrNull()?.let { return Outcome.StartFailed(it.message ?: it.toString()) }
        }
        // Don't wait out the discovery poll or a reconnect backoff.
        connectNow()
        return withTimeoutOrNull(connectTimeout) {
            state.first { it is ConnState.Connected }
            Outcome.Connected
        } ?: Outcome.TimedOut
    }

    private companion object {
        val CONNECT_TIMEOUT = 15.seconds
    }
}

/**
 * `task.dispatch`, with the `NOT_A_REPO` fallback: a worktree was asked for outside a git repository, so
 * [askRunWithoutWorktree] ("Not a git repository — run without a worktree?") and, if yes, the same request with
 * `worktree = false`. Returns null when the developer declines; other errors are thrown.
 */
internal class DispatchFlow(
    private val call: suspend (DispatchParams) -> DispatchResult,
    private val askRunWithoutWorktree: suspend () -> Boolean,
) {
    suspend fun dispatch(params: DispatchParams): DispatchResult? = try {
        call(params)
    } catch (e: RpcException) {
        if (e.code != NOT_A_REPO || params.worktree != true) throw e
        if (askRunWithoutWorktree()) call(params.copy(worktree = false)) else null
    }

    companion object {
        const val NOT_A_REPO = AgentActions.NOT_A_REPO
    }
}
