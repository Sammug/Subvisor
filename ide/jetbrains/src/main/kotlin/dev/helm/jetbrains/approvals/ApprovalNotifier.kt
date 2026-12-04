package dev.helm.jetbrains.approvals

import com.intellij.notification.Notification
import com.intellij.notification.NotificationAction
import com.intellij.notification.NotificationGroupManager
import com.intellij.notification.NotificationType
import com.intellij.openapi.application.EDT
import com.intellij.openapi.application.ModalityState
import com.intellij.openapi.application.asContextElement
import com.intellij.openapi.components.Service
import com.intellij.openapi.components.service
import com.intellij.openapi.project.Project
import com.intellij.openapi.startup.ProjectActivity
import com.intellij.openapi.util.text.StringUtil
import com.intellij.openapi.wm.ToolWindowManager
import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.rpc.HelmConnection
import dev.helm.jetbrains.settings.HelmSettings
import dev.helm.jetbrains.toolwindow.HelmToolWindowFactory
import dev.helm.jetbrains.toolwindow.HelmToolWindowHost
import dev.helm.jetbrains.toolwindow.displayTitle
import dev.helm.jetbrains.toolwindow.realPath
import dev.helm.jetbrains.toolwindow.visibleAgents
import dev.helm.protocol.AgentSummary
import dev.helm.protocol.Approval
import dev.helm.protocol.ApprovalDecision
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration.Companion.seconds

/** Starts the approval notifications and the VFS refresh after agents' edits when a project opens. */
class HelmApprovalsStartup : ProjectActivity {
    override suspend fun execute(project: Project) {
        service<EditRefresher>()
        project.service<ApprovalNotifier>().start()
    }
}

/**
 * A balloon in the `Helm approvals` group for each new approval of an agent in this project (as the tool window
 * lists them) that isn't shown in an open Helm tool window, with *Review* (opens the tool window on that agent) and
 * *Approve*. One balloon per approval id; it expires when the approval is no longer pending.
 */
@Service(Service.Level.PROJECT)
class ApprovalNotifier(private val project: Project, private val scope: CoroutineScope) {
    private val started = AtomicBoolean()
    private val connection = service<HelmConnection>()

    /** Approval ids already considered (bounded), so a reconnect's re-listing doesn't notify again. Collector-confined. */
    private val seen = LinkedHashSet<String>()

    /** Open balloons by approval id. EDT. */
    private val balloons = HashMap<String, Notification>()

    fun start() {
        if (!started.compareAndSet(false, true)) return
        scope.launch {
            val bases = listOfNotNull(project.basePath) +
                withContext(Dispatchers.IO) { listOfNotNull(project.basePath?.let(::realPath)) }
            connection.approvals.collect { pending ->
                for (a in pending.values) {
                    if (!seen.add(a.approvalId)) continue
                    if (seen.size > MAX_SEEN) seen.remove(seen.first())
                    launch { consider(a, bases.distinct()) }
                }
                withContext(Dispatchers.EDT + ModalityState.any().asContextElement()) {
                    (balloons.keys - pending.keys).forEach { balloons.remove(it)?.expire() }
                }
            }
        }
    }

    private suspend fun consider(a: Approval, bases: List<String>) {
        // An agent first seen through this very event has no cwd yet; agents.list fills it in a moment later.
        val agent = withTimeoutOrNull(AGENT_WAIT) {
            connection.agents.first { m -> m[a.agentId]?.let { it.cwd.isNotEmpty() || it.repoRoot != null } == true }
        }?.get(a.agentId) ?: connection.agents.value[a.agentId]
        if (agent != null && !inProject(agent, bases)) return
        withContext(Dispatchers.EDT + ModalityState.any().asContextElement()) {
            if (project.isDisposed || a.approvalId !in connection.approvals.value || shownInToolWindow(a.agentId)) return@withContext
            notify(a, agent)
        }
    }

    /** Listed in this project's tool window. Agents whose directory isn't known yet count as in every project. */
    private fun inProject(agent: AgentSummary, bases: List<String>): Boolean {
        if (agent.cwd.isEmpty() && agent.repoRoot == null) return true
        return visibleAgents(listOf(agent), bases, HelmSettings.getInstance().showAllProjects, emptySet()).isNotEmpty()
    }

    private fun shownInToolWindow(agentId: String): Boolean {
        val window = ToolWindowManager.getInstance(project).getToolWindow(HelmToolWindowFactory.ID) ?: return false
        return window.isVisible && project.service<HelmToolWindowHost>().panel?.shownAgent == agentId
    }

    private fun notify(a: Approval, agent: AgentSummary?) {
        val text = cardText(a, agent?.let(::displayTitle) ?: a.agentId)
        val n = NotificationGroupManager.getInstance().getNotificationGroup(GROUP)
            .createNotification(
                StringUtil.escapeXmlEntities(HelmBundle.message("approval.notification.title", text.title)),
                StringUtil.escapeXmlEntities(text.target),
                NotificationType.INFORMATION,
            )
        n.addAction(NotificationAction.createSimpleExpiring(HelmBundle.message("approval.notification.review")) { review(a.agentId) })
        n.addAction(NotificationAction.createSimpleExpiring(HelmBundle.message("approval.card.approve")) { approve(a) })
        n.whenExpired { if (balloons[a.approvalId] === n) balloons.remove(a.approvalId) }
        balloons[a.approvalId] = n
        n.notify(project)
    }

    private fun review(agentId: String) {
        val window = ToolWindowManager.getInstance(project).getToolWindow(HelmToolWindowFactory.ID) ?: return
        // The content is created on first activation; select once it exists.
        window.activate { project.service<HelmToolWindowHost>().panel?.select(agentId) }
    }

    private fun approve(a: Approval) {
        answer(project, a.approvalId, ApprovalDecision.Allow) { outcome ->
            val message = when (outcome) {
                RespondOutcome.Sent, RespondOutcome.Ignored -> return@answer
                RespondOutcome.AlreadyAnswered -> HelmBundle.message("approval.card.alreadyAnswered")
                RespondOutcome.NoLongerPending -> HelmBundle.message("approval.card.noLongerPending")
                RespondOutcome.Failed -> {
                    val status = service<ApprovalCards>().cards.value.find { it.approval.approvalId == a.approvalId }?.status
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
        private const val MAX_SEEN = 1000
        private val AGENT_WAIT = 2.seconds
    }
}
