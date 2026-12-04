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
import com.intellij.openapi.components.serviceIfCreated
import com.intellij.openapi.project.Project
import com.intellij.openapi.project.ProjectManager
import com.intellij.openapi.startup.ProjectActivity
import com.intellij.openapi.util.text.StringUtil
import com.intellij.openapi.wm.IdeFocusManager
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

/** Starts the approval notifications and the VFS refresh after agents' edits (once, on the first project). */
class HelmApprovalsStartup : ProjectActivity {
    override suspend fun execute(project: Project) {
        service<EditRefresher>()
        service<ApprovalNotifier>().start()
    }
}

/** Approval ids seen so far, bounded: [firstTime] is true once per id. Not thread-safe. */
internal class SeenOnce(private val max: Int = 1000) {
    private val seen = LinkedHashSet<String>()

    fun firstTime(id: String): Boolean {
        if (!seen.add(id)) return false
        if (seen.size > max) seen.remove(seen.first())
        return true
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

/**
 * One balloon in the `Helm approvals` group per approval id, across all open projects: for a new approval whose agent
 * isn't shown in any open Helm tool window, in the project chosen by [balloonProject]. *Review* opens that project's
 * tool window on the agent; *Approve* answers. The balloon is posted once the raw input is in (or the input gate has
 * passed, see [ApprovalCards]), and expires when the approval is no longer pending.
 */
@Service(Service.Level.APP)
class ApprovalNotifier(private val scope: CoroutineScope) {
    private val started = AtomicBoolean()
    private val connection = service<HelmConnection>()
    private val cards = service<ApprovalCards>()

    /** Open balloons by approval id. EDT. */
    private val balloons = HashMap<String, Notification>()

    fun start() {
        if (!started.compareAndSet(false, true)) return
        scope.launch {
            val seen = SeenOnce()
            connection.approvals.collect { pending ->
                for (a in pending.values) if (seen.firstTime(a.approvalId)) launch { consider(a) }
                withContext(Dispatchers.EDT + ModalityState.any().asContextElement()) {
                    (balloons.keys - pending.keys).forEach { balloons.remove(it)?.expire() }
                }
            }
        }
    }

    private suspend fun consider(a: Approval) {
        val id = a.approvalId
        // An agent first seen through this very event has no cwd yet; agents.list fills it in a moment later.
        val agent = withTimeoutOrNull(AGENT_WAIT) {
            connection.agents.first { m -> m[a.agentId]?.let { it.cwd.isNotEmpty() || it.repoRoot != null } == true }
        }?.get(a.agentId) ?: connection.agents.value[a.agentId]
        // Approve in the balloon only once the card could be approved too (raw input in, or the gate passed).
        val listed = withTimeoutOrNull(READY_WAIT) {
            cards.cards.first { l -> l.none { it.approval.approvalId == id } || l.any { it.approval.approvalId == id && it.inputReady } }
        }
        if (listed != null && listed.none { it.approval.approvalId == id }) return // settled (or answered here) meanwhile
        val latest = listed?.find { it.approval.approvalId == id }?.approval ?: connection.approvals.value[id] ?: return
        val bases = withContext(Dispatchers.IO) {
            ProjectManager.getInstance().openProjects.associateWith { p ->
                listOfNotNull(p.basePath, p.basePath?.let(::realPath)).distinct()
            }
        }
        withContext(Dispatchers.EDT + ModalityState.any().asContextElement()) {
            if (id !in connection.approvals.value || id in balloons) return@withContext
            val projects = ProjectManager.getInstance().openProjects.filter { !it.isDisposed }
            val target = balloonProject(
                projects,
                shows = { p -> shownInToolWindow(p, a.agentId) },
                lists = { p -> listedIn(agent, bases[p] ?: listOfNotNull(p.basePath)) },
                lastFocused = IdeFocusManager.getGlobalInstance().lastFocusedFrame?.project,
            ) ?: return@withContext
            notify(target, latest, agent)
        }
    }

    /** Listed in a project's tool window with these base paths. Agents whose directory isn't known yet: nowhere. */
    private fun listedIn(agent: AgentSummary?, bases: List<String>): Boolean {
        if (agent == null || (agent.cwd.isEmpty() && agent.repoRoot == null)) return false
        return visibleAgents(listOf(agent), bases, HelmSettings.getInstance().showAllProjects, emptySet()).isNotEmpty()
    }

    private fun shownInToolWindow(project: Project, agentId: String): Boolean {
        val window = ToolWindowManager.getInstance(project).getToolWindow(HelmToolWindowFactory.ID) ?: return false
        return window.isVisible && project.serviceIfCreated<HelmToolWindowHost>()?.panel?.shownAgent == agentId
    }

    private fun notify(project: Project, a: Approval, agent: AgentSummary?) {
        val text = cardText(a, agent?.let(::displayTitle) ?: a.agentId)
        val n = NotificationGroupManager.getInstance().getNotificationGroup(GROUP)
            .createNotification(
                StringUtil.escapeXmlEntities(HelmBundle.message("approval.notification.title", text.title)),
                StringUtil.escapeXmlEntities(text.target),
                NotificationType.INFORMATION,
            )
        n.addAction(NotificationAction.createSimpleExpiring(HelmBundle.message("approval.notification.review")) { review(project, a.agentId) })
        n.addAction(NotificationAction.createSimpleExpiring(HelmBundle.message("approval.card.approve")) { approve(project, a) })
        n.whenExpired { if (balloons[a.approvalId] === n) balloons.remove(a.approvalId) }
        balloons[a.approvalId] = n
        n.notify(project)
    }

    private fun review(project: Project, agentId: String) {
        if (project.isDisposed) return
        val window = ToolWindowManager.getInstance(project).getToolWindow(HelmToolWindowFactory.ID) ?: return
        // The content is created on first activation; select once it exists.
        window.activate { project.service<HelmToolWindowHost>().panel?.select(agentId) }
    }

    private fun approve(project: Project, a: Approval) {
        if (project.isDisposed) return
        answer(project, a.approvalId, ApprovalDecision.Allow) { outcome ->
            val message = when (outcome) {
                RespondOutcome.Sent, RespondOutcome.Ignored -> return@answer
                RespondOutcome.AlreadyAnswered -> HelmBundle.message("approval.card.alreadyAnswered")
                RespondOutcome.NoLongerPending -> HelmBundle.message("approval.card.noLongerPending")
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
        private val AGENT_WAIT = 2.seconds

        /** Longer than [ApprovalCards]' input gate, so a card that never gets its raw input still gets its balloon. */
        private val READY_WAIT = 3.seconds
    }
}
