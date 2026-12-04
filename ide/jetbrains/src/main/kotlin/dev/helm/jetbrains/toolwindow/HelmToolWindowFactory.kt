package dev.helm.jetbrains.toolwindow

import com.intellij.icons.AllIcons
import com.intellij.openapi.Disposable
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.application.ModalityState
import com.intellij.openapi.application.asContextElement
import com.intellij.openapi.components.Service
import com.intellij.openapi.components.service
import com.intellij.openapi.components.serviceIfCreated
import com.intellij.openapi.project.DumbAware
import com.intellij.openapi.project.DumbAwareAction
import com.intellij.openapi.project.Project
import com.intellij.openapi.util.Disposer
import com.intellij.openapi.wm.ToolWindow
import com.intellij.openapi.wm.ToolWindowFactory
import com.intellij.openapi.wm.ToolWindowManager
import com.intellij.ui.OnePixelSplitter
import com.intellij.ui.content.ContentFactory
import dev.helm.jetbrains.HelmBundle
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.job
import javax.swing.JComponent

/** The "Helm" tool window (id used by `OpenHelmAction`): agent list on the left, the selected agent on the right. */
class HelmToolWindowFactory : ToolWindowFactory, DumbAware {
    override fun createToolWindowContent(project: Project, toolWindow: ToolWindow) {
        val panel = HelmToolWindowPanel(project)
        val content = ContentFactory.getInstance().createContent(panel.component, null, false)
        Disposer.register(content, panel)
        toolWindow.contentManager.addContent(content)
        toolWindow.setTitleActions(listOf(ClearFinishedAction(panel)))
        project.service<HelmToolWindowHost>().panel = panel
    }

    companion object {
        const val ID = "Helm"
    }
}

/**
 * Opens the project's Helm tool window and selects [agentId] in it (now, or once it is listed). Used by the approval
 * balloon's *Review* and after *Send to Helm…*. EDT.
 */
internal fun showAgent(project: Project, agentId: String) {
    if (project.isDisposed) return
    val window = ToolWindowManager.getInstance(project).getToolWindow(HelmToolWindowFactory.ID) ?: return
    // The content is created on first activation; select once it exists.
    window.activate { project.service<HelmToolWindowHost>().panel?.select(agentId) }
}

/** Project-level coroutine scope (injected by the platform); the tool window's scope is a child of it. */
@Service(Service.Level.PROJECT)
class HelmProjectScope(val cs: CoroutineScope)

/** The project's Helm tool window content, once created (for the approval notifications). EDT. */
@Service(Service.Level.PROJECT)
class HelmToolWindowHost {
    internal var panel: HelmToolWindowPanel? = null
}

internal class HelmToolWindowPanel(private val project: Project) : Disposable {
    // Background by default; UI work switches to the EDT. Non-modal: the output view writes its document there.
    private val scope = project.service<HelmProjectScope>().cs.let { parent ->
        CoroutineScope(
            parent.coroutineContext + SupervisorJob(parent.coroutineContext.job) + Dispatchers.Default +
                ModalityState.nonModal().asContextElement(),
        )
    }
    private lateinit var list: AgentListPanel
    private val detail = AgentDetailPanel(project, scope) { id -> list.select(id) }.also { Disposer.register(this, it) }

    init {
        list = AgentListPanel(project, scope) { id -> detail.show(id) }
    }

    val component: JComponent = OnePixelSplitter(false, "Helm.ToolWindow.Splitter", 0.35f).apply {
        firstComponent = list.component
        secondComponent = detail.component
    }

    fun clearFinished() = list.clearFinished()

    /** The agent shown in the detail panel, if any. */
    val shownAgent: String? get() = detail.selectedAgent.value

    /** Selects [agentId] in the list (now, or once it is listed). */
    fun select(agentId: String) = list.select(agentId)

    override fun dispose() {
        scope.cancel()
        project.serviceIfCreated<HelmToolWindowHost>()?.let { if (it.panel === this) it.panel = null }
    }
}

private class ClearFinishedAction(private val panel: HelmToolWindowPanel) : DumbAwareAction(
    HelmBundle.message("toolwindow.clearFinished"),
    HelmBundle.message("toolwindow.clearFinished.description"),
    AllIcons.Actions.GC,
) {
    override fun actionPerformed(e: AnActionEvent) = panel.clearFinished()
}
