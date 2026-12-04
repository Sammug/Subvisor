package dev.helm.jetbrains.ui

import com.intellij.notification.NotificationGroupManager
import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnAction
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.components.service
import com.intellij.openapi.project.DumbAware
import com.intellij.openapi.project.Project
import com.intellij.openapi.wm.ToolWindowManager
import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.daemon.DaemonLauncher
import dev.helm.jetbrains.rpc.ConnState
import dev.helm.jetbrains.rpc.HelmConnection
import dev.helm.jetbrains.toolwindow.HelmToolWindowFactory

internal fun notifyStartFailed(project: Project?, message: String) {
    NotificationGroupManager.getInstance().getNotificationGroup("Helm")
        .createNotification(HelmBundle.message("notification.start.failed.title"), message, NotificationType.ERROR)
        .notify(project)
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

/** Placeholder: wired in Task 7 (terminal-session hooks). */
class ConnectTerminalSessionsAction : HelmAction() {
    override fun update(e: AnActionEvent) {
        e.presentation.isEnabled = false
    }

    override fun actionPerformed(e: AnActionEvent) {}
}

/** Placeholder: wired in Task 7 (terminal-session hooks). */
class DisconnectTerminalSessionsAction : HelmAction() {
    override fun update(e: AnActionEvent) {
        e.presentation.isEnabled = false
    }

    override fun actionPerformed(e: AnActionEvent) {}
}

internal fun notifySettingsFailed(message: String) {
    NotificationGroupManager.getInstance().getNotificationGroup("Helm")
        .createNotification(HelmBundle.message("settings.approvalTimeout.failed", message), NotificationType.ERROR)
        .notify(null)
}
