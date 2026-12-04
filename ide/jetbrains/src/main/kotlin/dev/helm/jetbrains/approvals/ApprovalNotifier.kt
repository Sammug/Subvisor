package dev.helm.jetbrains.approvals

import com.intellij.notification.Notification
import com.intellij.notification.NotificationAction
import com.intellij.notification.NotificationGroupManager
import com.intellij.notification.NotificationType
import com.intellij.openapi.application.ApplicationManager
import com.intellij.openapi.application.EDT
import com.intellij.openapi.application.ModalityState
import com.intellij.openapi.application.asContextElement
import com.intellij.openapi.components.Service
import com.intellij.openapi.components.service
import com.intellij.openapi.components.serviceIfCreated
import com.intellij.openapi.project.Project
import com.intellij.openapi.project.ProjectManager
import com.intellij.openapi.project.ProjectManagerListener
import com.intellij.openapi.startup.ProjectActivity
import com.intellij.openapi.util.text.StringUtil
import com.intellij.openapi.wm.IdeFocusManager
import com.intellij.openapi.wm.ToolWindowManager
import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.dispatch.HelmGitInfo
import dev.helm.jetbrains.rpc.HelmConnection
import dev.helm.jetbrains.settings.HelmSettings
import dev.helm.jetbrains.toolwindow.HelmToolWindowFactory
import dev.helm.jetbrains.toolwindow.HelmToolWindowHost
import dev.helm.jetbrains.toolwindow.displayTitle
import dev.helm.jetbrains.toolwindow.inThisProject
import dev.helm.jetbrains.toolwindow.realPath
import dev.helm.jetbrains.toolwindow.showAgent
import dev.helm.protocol.AgentSummary
import dev.helm.protocol.Approval
import dev.helm.protocol.ApprovalDecision
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** Starts the approval notifications and the VFS refresh after agents' edits (once, on the first project). */
class HelmApprovalsStartup : ProjectActivity {
    override suspend fun execute(project: Project) {
        service<EditRefresher>()
        service<ApprovalNotifier>().apply {
            start()
            projectOpened()
        }
    }
}

/**
 * The open project to post an approval's balloon in, or null for none: when some project shows the agent in its open
 * Helm tool window ([shows]), or no project is open. Otherwise one project: of those whose tool window lists the agent
 * ([lists]), the most recently focused one, else the first; when none lists it, the most recently focused project,
 * else the first, so an agent outside every open project still gets one balloon.
 */
internal fun <P> balloonProject(projects: List<P>, shows: (P) -> Boolean, lists: (P) -> Boolean, lastFocused: P?): P? {
    if (projects.isEmpty() || projects.any(shows)) return null
    val listing = projects.filter(lists)
    val candidates = listing.ifEmpty { projects }
    return lastFocused?.takeIf { it in candidates } ?: candidates.first()
}

/** A balloon's body (HTML): what the card shows, the target (path, command…) and, for `Bash`, its description. */
internal fun balloonContent(text: CardText): String =
    listOf(text.target, text.detail).filter { !it.isNullOrEmpty() }.joinToString("<br>") { StringUtil.escapeXmlEntities(it!!) }

/**
 * One balloon in the `Helm approvals` group per approval id, across all open projects: for a new approval whose agent
 * isn't shown in any open Helm tool window, in the project chosen by [balloonProject]. Sticky: it stays until the
 * approval is settled or the developer closes it. *Review* opens that project's tool window on the agent; *Approve*
 * answers, and is offered only when the card could approve (not while it shows the masked input). The balloon is posted once the raw input is in (or the input gate has
 * passed, see [ApprovalCards]), and expires when the approval is no longer pending. The decisions are made by a
 * [BalloonCoordinator] on the EDT.
 */
@Service(Service.Level.APP)
class ApprovalNotifier(scope: CoroutineScope) {
    private val started = AtomicBoolean()
    private val connection = service<HelmConnection>()
    private val cards = service<ApprovalCards>()
    /** The coordinator's context: every call into it goes through here. */
    private val ui = CoroutineScope(scope.coroutineContext + Dispatchers.EDT + ModalityState.any().asContextElement())
    private val coordinator = BalloonCoordinator(
        ui,
        connection.approvals,
        cards.cards,
        connection.agents,
        IdeBalloons(),
    )

    fun start() {
        if (started.compareAndSet(false, true)) coordinator.start()
    }

    /** A project opened: approvals that arrived with none open get their balloon now. */
    fun projectOpened() {
        ui.launch { coordinator.projectOpened() }
    }

    /** Its balloons move to another open project, if any. Right away on the EDT (the project still counts as open). */
    fun projectClosing(project: Project) {
        if (ApplicationManager.getApplication().isDispatchThread) coordinator.projectClosing(project)
        else ui.launch { coordinator.projectClosing(project) }
    }

    private inner class IdeBalloons : BalloonPlatform<Project, Notification> {
        override suspend fun projects(agent: AgentSummary?): Pair<List<Project>, Set<Project>> = withContext(Dispatchers.IO) {
            val open = ProjectManager.getInstance().openProjects.filter { !it.isDisposed }
            open to open.filter { p -> listedIn(agent, p) }.toSet()
        }

        override fun isOpen(project: Project) = !project.isDisposed && project.isOpen

        override fun shows(project: Project, agentId: String): Boolean {
            val window = ToolWindowManager.getInstance(project).getToolWindow(HelmToolWindowFactory.ID) ?: return false
            return window.isVisible && project.serviceIfCreated<HelmToolWindowHost>()?.panel?.shownAgent == agentId
        }

        override fun lastFocused(): Project? = IdeFocusManager.getGlobalInstance().lastFocusedFrame?.project

        override fun post(project: Project, approval: Approval, agent: AgentSummary?, canApprove: Boolean): Notification {
            val text = cardText(approval, agent?.let(::displayTitle) ?: approval.agentId)
            val n = NotificationGroupManager.getInstance().getNotificationGroup(GROUP)
                .createNotification(
                    StringUtil.escapeXmlEntities(HelmBundle.message("approval.notification.title", text.title)),
                    balloonContent(text),
                    NotificationType.INFORMATION,
                )
            n.addAction(NotificationAction.createSimpleExpiring(HelmBundle.message("approval.notification.review")) { showAgent(project, approval.agentId) })
            if (canApprove) {
                n.addAction(NotificationAction.createSimpleExpiring(HelmBundle.message("approval.card.approve")) { approve(project, approval) })
            }
            n.notify(project)
            return n
        }

        override fun expire(balloon: Notification) = balloon.expire()

        override fun isExpired(balloon: Notification) = balloon.isExpired
    }

    /**
     * Listed by [project]'s tool window because of the project filter (not because it asks for approval, which every
     * window lists). Agents whose directory isn't known yet: nowhere. I/O: off the EDT.
     */
    private fun listedIn(agent: AgentSummary?, project: Project): Boolean {
        if (agent == null || (agent.cwd.isEmpty() && agent.repoRoot == null)) return false
        if (HelmSettings.getInstance().showAllProjects) return true
        val bases = listOfNotNull(project.basePath, project.basePath?.let(::realPath)).distinct()
        val root = HelmGitInfo.repoRoot(project)
        return inThisProject(agent, bases, listOfNotNull(root, root?.let(::realPath)))
    }

    private fun approve(project: Project, a: Approval) {
        if (project.isDisposed) return
        answer(project, a.approvalId, ApprovalDecision.Allow) { outcome ->
            val message = when (outcome) {
                RespondOutcome.Sent, RespondOutcome.Ignored -> return@answer
                RespondOutcome.AlreadyAnswered -> HelmBundle.message("approval.card.alreadyAnswered")
                RespondOutcome.NoLongerPending -> HelmBundle.message("approval.card.noLongerPending")
                RespondOutcome.AnswerInTerminal -> HelmBundle.message("approval.card.answerInTerminal")
                RespondOutcome.Failed -> {
                    val status = cards.cards.value.find { it.approval.approvalId == a.approvalId }?.status
                    HelmBundle.message("approval.card.failed", (status as? CardStatus.Failed)?.reason.orEmpty())
                }
            }
            val type = if (outcome == RespondOutcome.Failed) NotificationType.WARNING else NotificationType.INFORMATION
            NotificationGroupManager.getInstance().getNotificationGroup(GROUP)
                .createNotification(StringUtil.escapeXmlEntities(message), type)
                .notify(project)
        }
    }

    companion object {
        /** The notification group (plugin.xml). */
        const val GROUP = "Helm approvals"
    }
}

/** Moves a closing project's approval balloons to another open project. */
class ApprovalProjectListener : ProjectManagerListener {
    override fun projectClosing(project: Project) {
        serviceIfCreated<ApprovalNotifier>()?.projectClosing(project)
    }
}
