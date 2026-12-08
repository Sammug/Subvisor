package dev.helm.jetbrains.toolwindow

import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.components.service
import com.intellij.openapi.project.DumbAwareAction
import com.intellij.openapi.project.Project
import dev.helm.jetbrains.toolwindow.AgentActions.Action

/** The tree's row actions (plugin.xml: toolbar and context menu). They act on the row selected in the project's Helm window. */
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

    private fun treeOf(project: Project): AgentTreePanel? = project.service<HelmToolWindowHost>().panel?.tree
}

internal class PauseAgentAction : AgentTreeAction(Action.Pause)
internal class ResumeAgentAction : AgentTreeAction(Action.Resume)
internal class StopAgentAction : AgentTreeAction(Action.Stop)
internal class ViewResultAction : AgentTreeAction(Action.ViewResult)
internal class PauseAllAction : AgentTreeAction(Action.PauseAll)
internal class ResumeAllAction : AgentTreeAction(Action.ResumeAll)

/** *Open as Board*: the board is built later; until then the action is listed but disabled. */
internal class OpenBoardAction : DumbAwareAction() {
    override fun getActionUpdateThread() = ActionUpdateThread.EDT

    override fun update(e: AnActionEvent) {
        e.presentation.isEnabled = e.project != null && boardAvailable()
    }

    override fun actionPerformed(e: AnActionEvent) {
        e.project?.let(::openBoard)
    }
}

/** Whether the board exists in this build. */
internal fun boardAvailable(): Boolean = false

/** Opens the project's board in an editor tab. */
@Suppress("UNUSED_PARAMETER")
internal fun openBoard(project: Project) {}
