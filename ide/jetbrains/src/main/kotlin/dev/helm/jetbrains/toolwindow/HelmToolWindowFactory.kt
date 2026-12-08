package dev.helm.jetbrains.toolwindow

import com.intellij.icons.AllIcons
import com.intellij.openapi.Disposable
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.application.EDT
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
import com.intellij.openapi.wm.ex.ToolWindowManagerListener
import com.intellij.ui.OnePixelSplitter
import com.intellij.ui.components.JBLabel
import com.intellij.ui.content.ContentFactory
import com.intellij.util.ui.JBUI
import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.hooks.HooksManager
import dev.helm.jetbrains.rpc.ConnState
import dev.helm.jetbrains.rpc.HelmConnection
import java.awt.BorderLayout
import javax.swing.JComponent
import javax.swing.JPanel
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** The "Helm" tool window (id used by `OpenHelmAction`): agent tree on the left, the selected agent on the right. */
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

/** Refreshes the terminal-hooks status (for the list's "Connect…" hint) when the Helm tool window is shown. */
internal class HelmToolWindowShownListener : ToolWindowManagerListener {
    override fun toolWindowShown(toolWindow: ToolWindow) {
        if (toolWindow.id == HelmToolWindowFactory.ID) service<HooksManager>().refreshIfStale(HooksManager.SHOWN_MAX_AGE)
    }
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
    internal lateinit var tree: AgentTreePanel
        private set
    private val detail = AgentDetailPanel(project, scope) { id -> tree.select(id) }.also { Disposer.register(this, it) }

    init {
        tree = AgentTreePanel(
            project,
            scope,
            onSelect = { id -> detail.show(id) },
            onViewResult = { id ->
                tree.select(id)
                detail.viewResult(id)
            },
        )
    }

    /** "Approvals unavailable on this machine…" ([approvalsBannerText]), across the whole window. */
    private val approvalsBanner = JBLabel("", AllIcons.General.Warning, JBLabel.LEFT).apply {
        border = JBUI.Borders.empty(4, 8)
        isVisible = false
    }

    val component: JComponent = JPanel(BorderLayout()).apply {
        add(approvalsBanner, BorderLayout.NORTH)
        add(
            OnePixelSplitter(false, "Helm.ToolWindow.Splitter", 0.35f).apply {
                firstComponent = tree.component
                secondComponent = detail.component
            },
            BorderLayout.CENTER,
        )
    }

    init {
        scope.launch {
            service<HelmConnection>().state.map(::approvalsBannerText).distinctUntilChanged().collect { text ->
                withContext(Dispatchers.EDT) {
                    approvalsBanner.text = text.orEmpty()
                    approvalsBanner.isVisible = text != null
                }
            }
        }
    }

    fun clearFinished() = tree.clearFinished()

    /** The agent shown in the detail panel, if any. */
    val shownAgent: String? get() = detail.selectedAgent.value

    /** Selects [agentId] in the tree (now, or once it is listed). */
    fun select(agentId: String) = tree.select(agentId)

    override fun dispose() {
        scope.cancel()
        project.serviceIfCreated<HelmToolWindowHost>()?.let { if (it.panel === this) it.panel = null }
    }
}

/**
 * The tool window's banner while connected to a daemon whose Helm-run agents can't ask for approvals (no hooks
 * plugin: spec §5.4, option 4), else null. The daemon doesn't report why, so there is no reason to add.
 */
internal fun approvalsBannerText(state: ConnState): String? =
    if (state is ConnState.Connected && !state.approvalsAvailable) HelmBundle.message("toolwindow.approvalsUnavailable") else null

private class ClearFinishedAction(private val panel: HelmToolWindowPanel) : DumbAwareAction(
    HelmBundle.message("toolwindow.clearFinished"),
    HelmBundle.message("toolwindow.clearFinished.description"),
    AllIcons.Actions.GC,
) {
    override fun actionPerformed(e: AnActionEvent) = panel.clearFinished()
}
