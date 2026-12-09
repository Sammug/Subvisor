package dev.subvisor.jetbrains.ui

import com.intellij.openapi.actionSystem.ActionManager
import com.intellij.openapi.actionSystem.ActionGroup
import com.intellij.openapi.application.EDT
import com.intellij.openapi.components.service
import com.intellij.openapi.project.Project
import com.intellij.openapi.ui.popup.JBPopupFactory
import com.intellij.openapi.wm.StatusBar
import com.intellij.openapi.wm.StatusBarWidget
import com.intellij.openapi.wm.StatusBarWidgetFactory
import com.intellij.util.Consumer
import dev.subvisor.jetbrains.SubvisorBundle
import dev.subvisor.jetbrains.daemon.DaemonLauncher
import dev.subvisor.jetbrains.daemon.TERMINAL_STATES
import dev.subvisor.jetbrains.rpc.ConnState
import dev.subvisor.jetbrains.rpc.SubvisorConnection
import dev.subvisor.jetbrains.rpc.SyncError
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import java.awt.Component
import java.awt.event.MouseEvent

/**
 * `Subvisor: Stopped` / `Subvisor: Starting…` (the plugin is starting it) / `Subvisor: Connecting…` (a daemon is advertised:
 * connecting, syncing or retrying) / `Subvisor: Running` / `Subvisor: Running · N agents · M approvals` (when either is > 0).
 */
internal fun statusText(state: ConnState, starting: Boolean, agents: Int, approvals: Int): String = when {
    state is ConnState.Connected ->
        if (agents > 0 || approvals > 0) {
            // `{0,number,0}` in the choice format: no locale grouping ("1,200").
            SubvisorBundle.message("status.running.counts", agents, approvals)
        } else {
            SubvisorBundle.message("status.running")
        }
    starting -> SubvisorBundle.message("status.starting")
    state is ConnState.Connecting -> SubvisorBundle.message("status.connecting")
    else -> SubvisorBundle.message("status.stopped")
}

/** The widget's tooltip: why a running daemon can't be synced with, when that is the case. */
internal fun statusTooltip(error: SyncError?): String =
    if (error == null) SubvisorBundle.message("status.tooltip")
    else SubvisorBundle.message("status.syncFailed", error.message, error.daemonVersion)

class SubvisorStatusBarWidgetFactory : StatusBarWidgetFactory {
    override fun getId(): String = WIDGET_ID

    override fun getDisplayName(): String = SubvisorBundle.message("group.Subvisor.Menu.text")

    override fun createWidget(project: Project): StatusBarWidget = error("createWidget(project, scope) is used")

    override fun createWidget(project: Project, scope: CoroutineScope): StatusBarWidget = SubvisorStatusBarWidget(project, scope)

    companion object {
        const val WIDGET_ID = "dev.subvisor.jetbrains.status"
    }
}

private class SubvisorStatusBarWidget(private val project: Project, private val scope: CoroutineScope) :
    StatusBarWidget, StatusBarWidget.TextPresentation {
    private var statusBar: StatusBar? = null

    @Volatile
    private var text = SubvisorBundle.message("status.stopped")

    @Volatile
    private var tooltip = SubvisorBundle.message("status.tooltip")

    override fun ID(): String = SubvisorStatusBarWidgetFactory.WIDGET_ID

    override fun getPresentation(): StatusBarWidget.WidgetPresentation = this

    override fun install(statusBar: StatusBar) {
        this.statusBar = statusBar
        val connection = service<SubvisorConnection>()
        val launcher = service<DaemonLauncher>()
        scope.launch(Dispatchers.EDT) {
            combine(connection.state, launcher.starting, connection.agents, connection.approvals, connection.syncError) {
                    s, starting, agents, approvals, error ->
                statusText(s, starting, agents.values.count { it.state !in TERMINAL_STATES }, approvals.size) to statusTooltip(error)
            }.distinctUntilChanged().collect { (t, tip) ->
                text = t
                tooltip = tip
                statusBar.updateWidget(ID())
            }
        }
    }

    override fun dispose() {
        statusBar = null
    }

    override fun getText(): String = text

    override fun getAlignment(): Float = Component.CENTER_ALIGNMENT

    override fun getTooltipText(): String = tooltip

    override fun getClickConsumer(): Consumer<MouseEvent> = Consumer { e ->
        val group = ActionManager.getInstance().getAction("Subvisor.Menu") as? ActionGroup ?: return@Consumer
        val popup = JBPopupFactory.getInstance().createActionGroupPopup(
            null, group, com.intellij.ide.DataManager.getInstance().getDataContext(e.component),
            JBPopupFactory.ActionSelectionAid.SPEEDSEARCH, false,
        )
        popup.showUnderneathOf(e.component)
    }
}
