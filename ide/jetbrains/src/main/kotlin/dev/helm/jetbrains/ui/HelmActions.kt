package dev.helm.jetbrains.ui

import com.intellij.notification.NotificationAction
import com.intellij.notification.NotificationGroupManager
import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnAction
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.application.EDT
import com.intellij.openapi.components.service
import com.intellij.openapi.ide.CopyPasteManager
import com.intellij.openapi.ui.Messages
import com.intellij.openapi.util.text.StringUtil
import com.intellij.openapi.project.DumbAware
import com.intellij.openapi.project.Project
import com.intellij.openapi.wm.ToolWindowManager
import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.daemon.DaemonLauncher
import dev.helm.jetbrains.hooks.HooksManager
import dev.helm.jetbrains.hooks.manualCommands
import dev.helm.jetbrains.rpc.ConnState
import dev.helm.jetbrains.rpc.HelmConnection
import dev.helm.jetbrains.rpc.SyncError
import dev.helm.jetbrains.toolwindow.HelmToolWindowFactory
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.awt.datatransfer.StringSelection

internal fun notifyStartFailed(project: Project?, message: String) {
    NotificationGroupManager.getInstance().getNotificationGroup("Helm")
        .createNotification(HelmBundle.message("notification.start.failed.title"), message, NotificationType.ERROR)
        .notify(project)
}

/** A running daemon the plugin can't sync with (see `HelmConnection.syncError`), with a way out: Stop Helm. */
internal fun notifySyncFailed(e: SyncError) {
    NotificationGroupManager.getInstance().getNotificationGroup("Helm")
        .createNotification(StringUtil.escapeXmlEntities(statusTooltip(e)), NotificationType.WARNING)
        .addAction(NotificationAction.createSimpleExpiring(HelmBundle.message("action.Helm.Stop.text")) {
            service<DaemonLauncher>().stopInBackground()
        })
        .notify(null)
}

abstract class HelmAction : AnAction(), DumbAware {
    override fun getActionUpdateThread(): ActionUpdateThread = ActionUpdateThread.BGT
    protected fun state(): ConnState = service<HelmConnection>().state.value
}

class StartHelmAction : HelmAction() {
    override fun update(e: AnActionEvent) {
        e.presentation.isEnabled = state() is ConnState.Stopped && !service<DaemonLauncher>().starting.value
    }

    override fun actionPerformed(e: AnActionEvent) {
        val project = e.project
        service<DaemonLauncher>().startInBackground { notifyStartFailed(project, it) }
    }
}

class StopHelmAction : HelmAction() {
    override fun update(e: AnActionEvent) {
        e.presentation.isEnabled = state() !is ConnState.Stopped
    }

    override fun actionPerformed(e: AnActionEvent) = service<DaemonLauncher>().stopInBackground()
}

/** Shows the Helm tool window ([HelmToolWindowFactory]). */
class OpenHelmAction : HelmAction() {
    override fun update(e: AnActionEvent) {
        e.presentation.isEnabled = e.project != null &&
            ToolWindowManager.getInstance(e.project!!).getToolWindow(HelmToolWindowFactory.ID) != null
    }

    override fun actionPerformed(e: AnActionEvent) {
        e.project?.let { ToolWindowManager.getInstance(it).getToolWindow(HelmToolWindowFactory.ID)?.activate(null) }
    }
}

/**
 * Connect (or repair) terminal-session hooks. The enabled state and text come from [HooksManager.cached]; `update()`
 * only asks for an asynchronous refresh, it never runs `helm`.
 */
class ConnectTerminalSessionsAction : HelmAction() {
    override fun update(e: AnActionEvent) {
        val hooks = service<HooksManager>()
        hooks.refreshIfStale()
        val s = hooks.cached.value
        val p = e.presentation
        p.text = HelmBundle.message(if (s != null && s.installed && !s.helmPathOk) "hooks.repair.text" else "hooks.connect.text")
        val blocked = s?.blockedByPolicy
        p.isEnabled = blocked == null && (s == null || !s.installed || !s.helmPathOk)
        p.description = blocked?.let { HelmBundle.message("hooks.blocked.tooltip", it) }
    }

    override fun actionPerformed(e: AnActionEvent) = connectTerminalSessions(e.project)
}

/** Explains, asks, then installs the hooks. Call on the EDT. */
fun connectTerminalSessions(project: Project?) {
    val ok = Messages.showOkCancelDialog(
        project,
        HelmBundle.message("hooks.connect.message"),
        HelmBundle.message("hooks.connect.title"),
        HelmBundle.message("hooks.connect.ok"),
        Messages.getCancelButton(),
        Messages.getQuestionIcon(),
    ) == Messages.OK
    if (!ok) return
    service<HooksManager>().launch {
        val r = service<HooksManager>().install()
        withContext(Dispatchers.EDT) {
            r.onSuccess { notifyHooks(project, HelmBundle.message("hooks.connect.done"), NotificationType.INFORMATION) }
                .onFailure { showManualCommands(project, it.message.orEmpty()) }
        }
    }
}

class DisconnectTerminalSessionsAction : HelmAction() {
    override fun update(e: AnActionEvent) {
        val hooks = service<HooksManager>()
        hooks.refreshIfStale()
        e.presentation.isEnabled = hooks.cached.value?.installed == true
    }

    override fun actionPerformed(e: AnActionEvent) {
        val project = e.project
        service<HooksManager>().launch {
            val r = service<HooksManager>().uninstall()
            withContext(Dispatchers.EDT) {
                r.onSuccess { notifyHooks(project, HelmBundle.message("hooks.disconnect.done"), NotificationType.INFORMATION) }
                    .onFailure {
                        Messages.showErrorDialog(project, it.message.orEmpty(), HelmBundle.message("hooks.disconnect.failed.title"))
                    }
            }
        }
    }
}

private fun notifyHooks(project: Project?, message: String, type: NotificationType) {
    NotificationGroupManager.getInstance().getNotificationGroup("Helm")
        .createNotification(message, type)
        .notify(project)
}

/** Shows what went wrong and the manual commands, with a Copy button for them. */
internal fun showManualCommands(project: Project?, output: String) {
    val commands = manualCommands(output)
    val fallback = "helm hooks install"
    val text = if (commands.isEmpty()) output + "\n\n" + HelmBundle.message("hooks.failed.fallback", fallback)
    else output + "\n\n" + HelmBundle.message("hooks.failed.manual") + "\n" + commands
    val copy = HelmBundle.message("hooks.failed.copy")
    val choice = Messages.showDialog(
        project, text, HelmBundle.message("hooks.failed.title"),
        arrayOf(copy, HelmBundle.message("hooks.failed.close")), 1, Messages.getErrorIcon(),
    )
    if (choice == 0) CopyPasteManager.getInstance().setContents(StringSelection(commands.ifEmpty { fallback }))
}

internal fun notifySettingsFailed(message: String) {
    NotificationGroupManager.getInstance().getNotificationGroup("Helm")
        .createNotification(HelmBundle.message("settings.approvalTimeout.failed", message), NotificationType.ERROR)
        .notify(null)
}
