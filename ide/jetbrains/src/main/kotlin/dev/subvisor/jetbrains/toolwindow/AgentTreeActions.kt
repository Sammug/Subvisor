package dev.subvisor.jetbrains.toolwindow

import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.notification.NotificationGroupManager
import com.intellij.notification.NotificationType
import com.intellij.openapi.application.EDT
import com.intellij.openapi.application.ModalityState
import com.intellij.openapi.application.asContextElement
import com.intellij.openapi.components.service
import com.intellij.openapi.project.DumbAwareAction
import com.intellij.openapi.project.Project
import dev.subvisor.jetbrains.SubvisorBundle
import dev.subvisor.jetbrains.board.openBoard
import dev.subvisor.jetbrains.toolwindow.AgentActions.Action
import dev.subvisor.protocol.AgentSummary
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** The tree's row actions (plugin.xml: toolbar and context menu). They act on the row selected in the project's Subvisor window. */
internal abstract class AgentTreeAction(private val action: Action) : DumbAwareAction() {
    override fun getActionUpdateThread() = ActionUpdateThread.EDT

    override fun update(e: AnActionEvent) {
        val can = e.project?.let(::treeOf)?.canRun(action) == true
        e.presentation.isEnabled = can
        // The toolbar keeps its buttons in place; a context menu lists only what applies.
        e.presentation.isVisible = can || !e.isFromContextMenu
    }

    override fun actionPerformed(e: AnActionEvent) {
        e.project?.let(::treeOf)?.run(action)
    }

    private fun treeOf(project: Project): AgentTreePanel? = project.service<SubvisorToolWindowHost>().panel?.tree
}

internal class PauseAgentAction : AgentTreeAction(Action.Pause)
internal class ResumeAgentAction : AgentTreeAction(Action.Resume)
internal class StopAgentAction : AgentTreeAction(Action.Stop)
internal class ViewResultAction : AgentTreeAction(Action.ViewResult)
internal class PauseAllAction : AgentTreeAction(Action.PauseAll)
internal class ResumeAllAction : AgentTreeAction(Action.ResumeAll)

/** *Open as Board*: opens (or focuses) the project's board tab. */
internal class OpenBoardAction : DumbAwareAction() {
    override fun getActionUpdateThread() = ActionUpdateThread.EDT

    override fun update(e: AnActionEvent) {
        e.presentation.isEnabled = e.project != null
    }

    override fun actionPerformed(e: AnActionEvent) {
        e.project?.let(::openBoard)
    }
}

/**
 * Runs [block] (an RPC for [a]) on the project's scope, so it isn't cancelled with the window that asked for it; a
 * failure is a "{label} failed: {reason}" notification titled with the agent.
 */
internal fun runAgentAction(project: Project, a: AgentSummary, labelKey: String, block: suspend () -> Unit) {
    project.service<SubvisorProjectScope>().cs.launch {
        try {
            block()
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            withContext(Dispatchers.EDT + ModalityState.nonModal().asContextElement()) {
                if (project.isDisposed) return@withContext
                NotificationGroupManager.getInstance().getNotificationGroup("Subvisor")
                    .createNotification(
                        displayTitle(a),
                        SubvisorBundle.message("detail.failed", SubvisorBundle.message(labelKey), AgentActions.describe(e)),
                        NotificationType.WARNING,
                    )
                    .notify(project)
            }
        }
    }
}
