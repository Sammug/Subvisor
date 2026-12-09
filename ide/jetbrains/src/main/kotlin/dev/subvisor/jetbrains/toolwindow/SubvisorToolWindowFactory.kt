package dev.subvisor.jetbrains.toolwindow

import com.intellij.icons.AllIcons
import com.intellij.openapi.Disposable
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.application.EDT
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
import dev.subvisor.jetbrains.SubvisorBundle
import dev.subvisor.jetbrains.hooks.HooksManager
import dev.subvisor.jetbrains.rpc.ConnState
import dev.subvisor.jetbrains.rpc.SubvisorConnection
import java.awt.BorderLayout
import javax.swing.JComponent
import javax.swing.JPanel
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** The "Subvisor" tool window (id used by `OpenSubvisorAction`): agent tree on the left, the selected agent on the right. */
class SubvisorToolWindowFactory : ToolWindowFactory, DumbAware {
    override fun createToolWindowContent(project: Project, toolWindow: ToolWindow) {
        val panel = SubvisorToolWindowPanel(project)
        val content = ContentFactory.getInstance().createContent(panel.component, null, false)
        Disposer.register(content, panel)
        toolWindow.contentManager.addContent(content)
        toolWindow.setTitleActions(listOf(ClearFinishedAction(panel)))
        project.service<SubvisorToolWindowHost>().panel = panel
    }

    companion object {
        const val ID = "Subvisor"
    }
}

/**
 * Opens the project's Subvisor tool window and selects [agentId] in it (now, or once it is listed). Used by the approval
 * balloon's *Review* and after *Send to Subvisor…*. EDT.
 */
internal fun showAgent(project: Project, agentId: String) {
    if (project.isDisposed) return
    val window = ToolWindowManager.getInstance(project).getToolWindow(SubvisorToolWindowFactory.ID) ?: return
    // The content is created on first activation; select once it exists.
    window.activate { project.service<SubvisorToolWindowHost>().panel?.select(agentId) }
}

/** Refreshes the terminal-hooks status (for the list's "Connect…" hint) when the Subvisor tool window is shown. */
internal class SubvisorToolWindowShownListener : ToolWindowManagerListener {
    override fun toolWindowShown(toolWindow: ToolWindow) {
        if (toolWindow.id == SubvisorToolWindowFactory.ID) service<HooksManager>().refreshIfStale(HooksManager.SHOWN_MAX_AGE)
    }
}

/** Project-level coroutine scope (injected by the platform); the tool window's scope is a child of it. */
@Service(Service.Level.PROJECT)
class SubvisorProjectScope(val cs: CoroutineScope)

/** The project's Subvisor tool window content, once created (for the approval notifications). EDT. */
@Service(Service.Level.PROJECT)
class SubvisorToolWindowHost {
    internal var panel: SubvisorToolWindowPanel? = null
}

internal class SubvisorToolWindowPanel(private val project: Project) : Disposable {
    // Background by default; UI work switches to the EDT. Non-modal: the output view writes its document there.
    private val scope = uiScope(project)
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
            OnePixelSplitter(false, "Subvisor.ToolWindow.Splitter", 0.35f).apply {
                firstComponent = tree.component
                secondComponent = detail.component
            },
            BorderLayout.CENTER,
        )
    }

    init {
        scope.launch {
            service<SubvisorConnection>().state.map(::approvalsBannerText).distinctUntilChanged().collect { text ->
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
        project.serviceIfCreated<SubvisorToolWindowHost>()?.let { if (it.panel === this) it.panel = null }
    }
}

/**
 * The tool window's banner while connected to a daemon whose Subvisor-run agents can't ask for approvals (no hooks
 * plugin: spec §5.4, option 4), else null. The daemon doesn't report why, so there is no reason to add.
 */
internal fun approvalsBannerText(state: ConnState): String? =
    if (state is ConnState.Connected && !state.approvalsAvailable) SubvisorBundle.message("toolwindow.approvalsUnavailable") else null

private class ClearFinishedAction(private val panel: SubvisorToolWindowPanel) : DumbAwareAction(
    SubvisorBundle.message("toolwindow.clearFinished"),
    SubvisorBundle.message("toolwindow.clearFinished.description"),
    AllIcons.Actions.GC,
) {
    override fun actionPerformed(e: AnActionEvent) = panel.clearFinished()
}
