package dev.subvisor.jetbrains.toolwindow

import com.intellij.notification.NotificationGroupManager
import com.intellij.notification.NotificationType
import com.intellij.openapi.Disposable
import com.intellij.openapi.application.EDT
import com.intellij.openapi.application.ModalityState
import com.intellij.openapi.application.asContextElement
import com.intellij.openapi.components.service
import com.intellij.openapi.diagnostic.logger
import com.intellij.openapi.ide.CopyPasteManager
import com.intellij.openapi.project.Project
import com.intellij.openapi.ui.DialogWrapper
import com.intellij.openapi.ui.MessageDialogBuilder
import com.intellij.openapi.ui.Messages
import com.intellij.openapi.util.Disposer
import com.intellij.openapi.util.text.StringUtil
import com.intellij.ui.components.ActionLink
import com.intellij.ui.components.JBLabel
import com.intellij.ui.components.JBPanelWithEmptyText
import com.intellij.ui.components.JBScrollPane
import com.intellij.ui.components.JBTextArea
import com.intellij.ui.components.JBTextField
import com.intellij.util.ui.FormBuilder
import com.intellij.util.ui.JBFont
import com.intellij.util.ui.JBUI
import com.intellij.util.ui.NamedColorUtil
import com.intellij.util.ui.UIUtil
import dev.subvisor.jetbrains.SubvisorBundle
import dev.subvisor.jetbrains.approvals.ApprovalCard
import dev.subvisor.jetbrains.approvals.ApprovalCards
import dev.subvisor.jetbrains.approvals.CardModel
import dev.subvisor.jetbrains.rpc.ConnState
import dev.subvisor.jetbrains.rpc.SubvisorConnection
import dev.subvisor.jetbrains.rpc.RpcException
import dev.subvisor.jetbrains.rpc.call
import dev.subvisor.jetbrains.toolwindow.AgentActions.Action
import dev.subvisor.protocol.AgentIdParams
import dev.subvisor.protocol.AgentResult
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentStateResult
import dev.subvisor.protocol.AgentSummary
import dev.subvisor.protocol.EventKind
import dev.subvisor.protocol.InjectDelivery
import dev.subvisor.protocol.InjectParams
import dev.subvisor.protocol.InjectResult
import dev.subvisor.protocol.TakeOverParams
import dev.subvisor.protocol.TakeOverResult
import dev.subvisor.protocol.WorktreeRemoveParams
import java.awt.BorderLayout
import java.awt.CardLayout
import java.awt.Dimension
import java.awt.FlowLayout
import java.awt.datatransfer.StringSelection
import java.time.Instant
import javax.swing.BoxLayout
import javax.swing.JButton
import javax.swing.JComponent
import javax.swing.JPanel
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonObject

/**
 * The selected agent: header (title, cwd, branch/worktree), live output, its pending approval cards ([ApprovalCard]),
 * the message box and the per-agent action buttons ([AgentActions.available]).
 *
 * RPCs run on the project's scope ([SubvisorProjectScope]), so an End session or Take over in flight isn't cancelled
 * when the tool window closes, only with the project they show dialogs for; the UI is only touched on the EDT, and
 * not after [dispose].
 */
internal class AgentDetailPanel(
    private val project: Project,
    private val scope: CoroutineScope,
    /** Selects another agent in the list (the new agent after Take over). */
    private val selectAgent: (String) -> Unit,
) : Disposable {
    private val connection = service<SubvisorConnection>()
    private val approvals = service<ApprovalCards>()

    /** The shown agent's approval cards by approval id, in [approvalSlot]. EDT. */
    private val cardViews = LinkedHashMap<String, ApprovalCard>()
    private val selected = MutableStateFlow<String?>(null)
    private val output = OutputView().also { Disposer.register(this, it) }

    /** Agents with an action in flight: their buttons are disabled until it ends. */
    private val busy = mutableSetOf<String>()
    private var summary: AgentSummary? = null
    private var connected = false
    private var disposed = false
    private var eventsJob: Job? = null
    private var generation = 0

    private val title = JBLabel().apply { font = JBFont.label().asBold() }
    private val subtitle = JBLabel().apply { foreground = UIUtil.getContextHelpForeground() }
    private val subagentInfo = JBLabel().apply { foreground = UIUtil.getContextHelpForeground() }
    private val follow = ActionLink("") { followId?.let(selectAgent) }.apply { isVisible = false }
    private var followId: String? = null

    /** The agent shown, if any (for the approval cards in [approvalSlot]). */
    val selectedAgent: StateFlow<String?> = selected.asStateFlow()

    /** Approval cards for the shown agent. Hidden while empty. */
    val approvalSlot: JPanel = JPanel().apply {
        layout = BoxLayout(this, BoxLayout.Y_AXIS)
        isVisible = false
    }

    /** The agent view (header, output, cards, message box), once built: [cardsPane]'s height is capped by its height. */
    private var agentView: JComponent? = null

    /** [approvalSlot], scrolling within a capped height so cards never squeeze the output to nothing. */
    private val cardsPane = CardsScrollPane(approvalSlot) { agentView?.height ?: 0 }.apply { isVisible = false }

    private val message = JBTextField().apply {
        emptyText.text = SubvisorBundle.message("detail.message.placeholder")
        addActionListener { send() }
    }
    private val hint = JBLabel().apply { border = JBUI.Borders.empty(2, 0) }

    private val messageRow = JPanel(BorderLayout(JBUI.scale(6), 0))
    private val resultView = ResultView(project) { summary?.let(::displayTitle).orEmpty() }.apply { isVisible = false }
        .also { Disposer.register(this, it) }

    /** The agent whose result [resultView] shows, and the fetch in flight. */
    private var resultFor: String? = null
    private var resultJob: Job? = null

    private val sendButton = JButton(SubvisorBundle.message("action.send")).apply { addActionListener { send() } }
    private val buttons: Map<Action, JButton> = linkedMapOf(
        Action.Stop to JButton().apply { addActionListener { stop() } },
        Action.Done to button("action.done", "action.done.tooltip") { done() },
        Action.EndSession to button("action.endSession", "action.endSession.tooltip") { endSession() },
        Action.TakeOver to button("action.takeOver", "action.takeOver.tooltip") { takeOver() },
        Action.RemoveWorktree to button("action.removeWorktree", "action.removeWorktree.tooltip") { removeWorktree() },
    )

    private val cards = CardLayout()
    val component: JComponent = JPanel(cards).apply {
        add(JBPanelWithEmptyText().withEmptyText(SubvisorBundle.message("detail.empty")), EMPTY)
        add(agentPanel(), AGENT)
    }

    init {
        cards.show(component, EMPTY)
        scope.launch {
            combine(selected, connection.agents, connection.state) { id, agents, state -> Triple(id, id?.let { agents[it] }, state) }
                .conflate()
                .collect { (id, a, state) ->
                    withContext(Dispatchers.EDT) { if (!disposed && id == selected.value) render(a, state) }
                    delay(THROTTLE)
                }
        }
        scope.launch {
            combine(selected, approvals.cards, connection.agents, connection.daemonSettings) { id, cards, agents, settings ->
                val a = id?.let { agents[it] }
                CardsView(
                    id,
                    cards.filter { it.approval.agentId == id },
                    a?.let(::displayTitle) ?: id.orEmpty(),
                    a?.cwd?.ifEmpty { null },
                    settings?.terminalApprovalTimeoutSecs,
                )
            }
                .conflate()
                .collect { v -> withContext(Dispatchers.EDT) { if (!disposed && v.agentId == selected.value) renderCards(v) } }
        }
    }

    private data class CardsView(
        val agentId: String?,
        val cards: List<CardModel>,
        val agentTitle: String,
        val cwd: String?,
        val timeoutSecs: Long? = null,
    )

    /** What [approvalSlot] shows. EDT. */
    private var shownCards: CardsView? = null

    /** Shows [v]'s cards: new ones added, gone ones removed, the rest updated in place. EDT. */
    private fun renderCards(v: CardsView) {
        if (v == shownCards) return // agents change on every event
        val sameCards = shownCards?.cards?.map { it.approval.approvalId } == v.cards.map { it.approval.approvalId }
        shownCards = v
        val ids = v.cards.map { it.approval.approvalId }.toSet()
        cardViews.keys.filter { it !in ids }.forEach { cardViews.remove(it)?.dispose() }
        for (c in v.cards) {
            cardViews.getOrPut(c.approval.approvalId) { ApprovalCard(project, scope, c) }.update(c, v.agentTitle, v.cwd, v.timeoutSecs)
        }
        if (!sameCards) {
            // Only when cards come or go: re-adding a component drops a focused button's focus.
            approvalSlot.removeAll()
            v.cards.forEach { c -> approvalSlot.add(cardViews.getValue(c.approval.approvalId).component.apply { alignmentX = JComponent.LEFT_ALIGNMENT }) }
        }
        approvalSlot.isVisible = v.cards.isNotEmpty()
        cardsPane.isVisible = v.cards.isNotEmpty()
        cardsPane.revalidate()
        cardsPane.repaint()
    }

    private fun agentPanel(): JComponent {
        val header = JPanel().apply {
            layout = BoxLayout(this, BoxLayout.Y_AXIS)
            border = JBUI.Borders.empty(6, 8)
            add(title)
            add(subtitle)
            add(subagentInfo)
            add(follow)
        }
        messageRow.apply {
            add(message, BorderLayout.CENTER)
            add(sendButton, BorderLayout.EAST)
        }
        val buttonRow = JPanel(FlowLayout(FlowLayout.LEFT, JBUI.scale(4), 0)).apply {
            buttons.values.forEach { add(it) }
        }
        val bottom = JPanel().apply {
            layout = BoxLayout(this, BoxLayout.Y_AXIS)
            border = JBUI.Borders.empty(4, 8, 6, 8)
            listOf(cardsPane, messageRow, hint, buttonRow).forEach {
                it.alignmentX = JComponent.LEFT_ALIGNMENT
                add(it)
            }
        }
        return JPanel(BorderLayout()).apply {
            add(header, BorderLayout.NORTH)
            add(JPanel(BorderLayout()).apply {
                add(resultView, BorderLayout.NORTH)
                add(output.component, BorderLayout.CENTER)
            }, BorderLayout.CENTER)
            add(bottom, BorderLayout.SOUTH)
        }.also { agentView = it }
    }

    /** Shows [agentId]'s output from its first event, or the empty state. EDT. */
    fun show(agentId: String?) {
        if (agentId == selected.value) return
        selected.value = agentId
        eventsJob?.cancel()
        val gen = ++generation
        output.clear()
        hint.text = ""
        followId = null
        follow.isVisible = false
        message.text = ""
        summary = null
        resultJob?.cancel()
        if (pendingFocus != agentId) pendingFocus = null
        resultFor = null
        resultView.isVisible = false
        renderCards(CardsView(agentId, emptyList(), "", null))
        if (agentId == null) {
            cards.show(component, EMPTY)
            return
        }
        render(connection.agents.value[agentId], connection.state.value)
        cards.show(component, AGENT)
        eventsJob = scope.launch { followEvents(agentId, gen) }
    }

    /** Folds the agent's events into an [OutputModel] off the EDT; the view takes a snapshot at most every 100 ms. */
    private suspend fun followEvents(agentId: String, gen: Int) = coroutineScope {
        val model = OutputModel(descriptionOf = { id -> connection.agents.value[id]?.let(::displayTitle) })
        val dirty = Channel<Unit>(Channel.CONFLATED)
        launch {
            connection.events(agentId).collect { ev ->
                synchronized(model) { model.apply(ev) }
                dirty.trySend(Unit)
                // A resumed subagent can produce a second result: the latest wins.
                if (ev.kind == EventKind.SubagentResult) withContext(Dispatchers.EDT) { if (gen == generation && !disposed) fetchResult(agentId, force = true) }
                if (ev.kind == EventKind.SessionEnded) {
                    (ev.payload as? JsonObject).str("takenOverBy")?.let { newId ->
                        withContext(Dispatchers.EDT) { if (gen == generation) showFollow(newId) }
                    }
                }
            }
        }
        for (ignored in dirty) {
            val (lines, dropped) = synchronized(model) { model.lines to model.dropped }
            withContext(Dispatchers.EDT) { if (gen == generation && !disposed) output.show(lines, dropped) }
            delay(REDRAW)
        }
    }

    private fun showFollow(newId: String) {
        followId = newId
        val name = connection.agents.value[newId]?.let(::displayTitle) ?: newId
        follow.text = SubvisorBundle.message("detail.followTakeOver", name)
        follow.isVisible = true
    }

    private fun render(a: AgentSummary?, state: ConnState) {
        summary = a
        connected = state is ConnState.Connected
        if (a == null) {
            buttons.values.forEach { it.isVisible = false }
            sendButton.isEnabled = false
            message.isEnabled = false
            return
        }
        val sub = a.isSubagent
        messageRow.isVisible = !sub
        subagentInfo.isVisible = sub
        if (sub) {
            val lines = subagentHeaderLines(a, Instant.now())
            title.text = lines.first()
            subagentInfo.text = "<html>" + lines.drop(1).joinToString("<br>") { StringUtil.escapeXmlEntities(it) } + "</html>"
            if (a.hasResult) fetchResult(a.agentId, force = false) else if (resultFor == null) resultView.isVisible = false
        } else {
            title.text = displayTitle(a)
        }
        subtitle.text = listOfNotNull(
            a.cwd.ifEmpty { null },
            a.branch?.let { SubvisorBundle.message("detail.branch", it) },
            a.worktreePath?.let { SubvisorBundle.message("detail.worktree", it) },
        ).joinToString("  ·  ")
        val available = AgentActions.available(a, connection.agents.value.values.filter { it.parentAgentId == a.agentId })
        val enabled = connected && a.agentId !in busy
        for ((action, b) in buttons) {
            b.isVisible = action in available
            b.isEnabled = enabled
        }
        buttons.getValue(Action.Stop).apply {
            text = AgentActions.stopLabel(a)
            toolTipText = SubvisorBundle.message(if (AgentActions.stopKills(a)) "action.stop.kill.tooltip" else "action.stop.soft.tooltip")
        }
        buttons.getValue(Action.Done).apply {
            val key = AgentActions.doneLabelKey(a)
            text = SubvisorBundle.message(key)
            toolTipText = SubvisorBundle.message("$key.tooltip")
        }
        val canSend = connected && Action.Send in available
        message.isEnabled = canSend
        sendButton.isEnabled = canSend && a.agentId !in busy
    }

    /**
     * Loads [agentId]'s result (`agent.result`, off the EDT) into [resultView]. Without [force], only the first time
     * for the shown agent. No result yet (-32017) or a failure leaves the view hidden. EDT.
     */
    private fun fetchResult(agentId: String, force: Boolean) {
        if (!force && resultFor == agentId) return
        resultFor = agentId
        resultJob?.cancel()
        val gen = generation
        resultJob = scope.launch {
            val r = try {
                connection.call<AgentIdParams, AgentResult>("agent.result", AgentIdParams(agentId))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                if (!(e is RpcException && e.code == NO_RESULT)) LOG.info("agent.result for $agentId failed: ${e.message}")
                return@launch
            }
            withContext(Dispatchers.EDT) {
                if (gen == generation && !disposed) {
                    resultView.show(r.text)
                    resultView.isVisible = true
                    resultView.revalidate()
                    if (pendingFocus == agentId) {
                        pendingFocus = null
                        resultView.focusResult()
                    }
                }
            }
        }
    }

    /** The agent whose result to focus once it is loaded (*View Result* before the result view has it). */
    private var pendingFocus: String? = null

    /** *View Result* for [agentId] (already selected): its result scrolled into view and focused, once loaded. EDT. */
    fun viewResult(agentId: String) {
        if (selected.value == agentId && resultView.isVisible) {
            resultView.focusResult()
        } else {
            pendingFocus = agentId
            summary?.takeIf { it.agentId == agentId && it.hasResult }?.let { fetchResult(agentId, force = false) }
        }
    }

    private fun refresh() = render(summary, connection.state.value)

    // --- Actions. Each starts on the EDT (a click) and runs its RPC on the project scope. ---

    private fun send() {
        val a = summary ?: return
        val text = message.text.trim()
        if (text.isEmpty() || !sendButton.isEnabled) return
        perform(a, "action.send", { connection.call<InjectParams, InjectResult>("agent.inject", InjectParams(a.agentId, text)) }) { r ->
            if (selected.value == a.agentId) {
                if (message.text.trim() == text) message.text = ""
                info(if (r.delivered == InjectDelivery.Queued) SubvisorBundle.message("detail.queued") else "")
            }
        }
    }

    private fun stop() {
        val a = summary ?: return
        val kill = AgentActions.stopKills(a)
        // agent.stop kills a Subvisor-run agent: confirm. A terminal session's soft stop is harmless.
        if (kill) {
            val ok = MessageDialogBuilder.okCancel(SubvisorBundle.message("dialog.stop.title"), SubvisorBundle.message("dialog.stop.message"))
                .yesText(SubvisorBundle.message("dialog.stop.ok"))
                .asWarning()
                .ask(project)
            if (!ok) return
        }
        val label = if (kill) "action.stop.kill" else "action.stop.soft"
        perform(a, label, { connection.call<AgentIdParams, AgentStateResult>("agent.stop", AgentIdParams(a.agentId)) }) {
            if (a.origin == AgentOrigin.Terminal && selected.value == a.agentId) info(SubvisorBundle.message("detail.softStopped"))
        }
    }

    private fun done() {
        val a = summary ?: return
        perform(a, AgentActions.doneLabelKey(a), { connection.call<AgentIdParams, AgentStateResult>("agent.finish", AgentIdParams(a.agentId)) }) {}
    }

    private fun endSession() {
        val a = summary ?: return
        val ok = MessageDialogBuilder.okCancel(SubvisorBundle.message("dialog.endSession.title"), SubvisorBundle.message("dialog.endSession.message"))
            .yesText(SubvisorBundle.message("dialog.endSession.ok"))
            .ask(project)
        if (!ok) return
        perform(a, "action.endSession", {
            connection.call<AgentIdParams, AgentStateResult>("agent.endSession", AgentIdParams(a.agentId), timeout = END_TIMEOUT)
        }) {}
    }

    private fun takeOver() {
        val a = summary ?: return
        val dialog = TakeOverDialog(project)
        if (!dialog.showAndGet()) return
        val text = dialog.message.ifBlank { null }
        perform(
            a,
            "action.takeOver",
            { connection.call<TakeOverParams, TakeOverResult>("agent.takeOver", TakeOverParams(a.agentId, text), timeout = TAKE_OVER_TIMEOUT) },
            onError = { e ->
                val command = (e as? RpcException)?.let(AgentActions::resumeCommand)
                if (e is RpcException && e.code == AgentActions.TAKEOVER_FAILED && !project.isDisposed) {
                    showTakeOverFailed(e.message ?: "", command)
                    true
                } else {
                    false
                }
            },
        ) { r -> if (!disposed) selectAgent(r.newAgentId) }
    }

    private fun removeWorktree() {
        removeWorktree(summary ?: return, force = false)
    }

    private fun removeWorktree(a: AgentSummary, force: Boolean) {
        val path = a.worktreePath ?: return
        if (!force) {
            val ok = MessageDialogBuilder.okCancel(
                SubvisorBundle.message("dialog.removeWorktree.title"),
                SubvisorBundle.message("dialog.removeWorktree.message", path),
            ).yesText(SubvisorBundle.message("dialog.removeWorktree.ok")).ask(project)
            if (!ok) return
        }
        perform(
            a,
            "action.removeWorktree",
            { connection.call<WorktreeRemoveParams, JsonObject>("worktree.remove", WorktreeRemoveParams(a.agentId, force)) },
            onError = { e ->
                val files = (e as? RpcException)?.let(AgentActions::changedFiles)
                if (files != null && !force && !project.isDisposed) {
                    if (confirmDirty(path, files)) removeWorktree(a, force = true)
                    true
                } else {
                    false
                }
            },
        ) {}
    }

    private fun confirmDirty(path: String, files: List<String>): Boolean {
        val shown = files.take(MAX_FILES).joinToString("\n") +
            if (files.size > MAX_FILES) "\n" + SubvisorBundle.message("dialog.removeWorktree.dirty.more", (files.size - MAX_FILES).toString()) else ""
        return MessageDialogBuilder.okCancel(
            SubvisorBundle.message("dialog.removeWorktree.title"),
            SubvisorBundle.message("dialog.removeWorktree.dirty", path, shown),
        ).yesText(SubvisorBundle.message("dialog.removeWorktree.force")).asWarning().ask(project)
    }

    private fun showTakeOverFailed(reason: String, command: String?) {
        val title = SubvisorBundle.message("dialog.takeOver.failed.title")
        if (command == null) {
            Messages.showErrorDialog(project, SubvisorBundle.message("dialog.takeOver.failed.message", reason), title)
            return
        }
        val choice = Messages.showDialog(
            project,
            SubvisorBundle.message("dialog.takeOver.failed.resume", reason, command),
            title,
            arrayOf(SubvisorBundle.message("dialog.takeOver.failed.copy"), SubvisorBundle.message("dialog.takeOver.failed.close")),
            0,
            Messages.getErrorIcon(),
        )
        if (choice == 0) CopyPasteManager.getInstance().setContents(StringSelection(command))
    }

    /**
     * Runs [call] on the project scope with [a]'s buttons disabled, then [onSuccess] or the error handling on
     * the EDT. [onError] returns true when it handled the error; otherwise it is shown under the message box (or as
     * a notification when another agent is shown by then).
     */
    private fun <R> perform(
        a: AgentSummary,
        labelKey: String,
        call: suspend () -> R,
        onError: (Throwable) -> Boolean = { false },
        onSuccess: (R) -> Unit,
    ) {
        if (!busy.add(a.agentId)) return
        info("")
        refresh()
        project.service<SubvisorProjectScope>().cs.launch {
            val result = try {
                Result.success(call())
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                LOG.info("$labelKey on ${a.agentId} failed: ${e.message}")
                Result.failure(e)
            }
            withContext(Dispatchers.EDT + ModalityState.nonModal().asContextElement()) {
                busy -= a.agentId
                if (disposed || project.isDisposed) return@withContext
                result.onSuccess(onSuccess).onFailure { e -> if (!onError(e)) showError(a, labelKey, e) }
                refresh()
            }
        }
    }

    private fun showError(a: AgentSummary, labelKey: String, e: Throwable) {
        val label = SubvisorBundle.message(labelKey).removeSuffix("…")
        val text = SubvisorBundle.message("detail.failed", label, AgentActions.describe(e))
        if (selected.value == a.agentId) {
            hint.foreground = NamedColorUtil.getErrorForeground()
            hint.text = text
        } else {
            NotificationGroupManager.getInstance().getNotificationGroup("Subvisor")
                .createNotification(displayTitle(a), text, NotificationType.WARNING)
                .notify(project)
        }
    }

    private fun info(text: String) {
        hint.foreground = UIUtil.getContextHelpForeground()
        hint.text = text
    }

    private fun button(textKey: String, tooltipKey: String, onClick: () -> Unit) = JButton(SubvisorBundle.message(textKey)).apply {
        toolTipText = SubvisorBundle.message(tooltipKey)
        addActionListener { onClick() }
    }

    override fun dispose() {
        disposed = true
        eventsJob?.cancel()
        cardViews.values.forEach { it.dispose() }
        cardViews.clear()
    }

    private class TakeOverDialog(project: Project) : DialogWrapper(project) {
        private val area = JBTextArea(3, 40).apply { lineWrap = true; wrapStyleWord = true }
        val message: String get() = area.text.trim()

        init {
            title = SubvisorBundle.message("dialog.takeOver.title")
            setOKButtonText(SubvisorBundle.message("dialog.takeOver.ok"))
            init()
        }

        override fun createCenterPanel(): JComponent = FormBuilder.createFormBuilder()
            .addComponent(JBLabel(SubvisorBundle.message("dialog.takeOver.message")))
            .addVerticalGap(JBUI.scale(8))
            .addLabeledComponent(SubvisorBundle.message("dialog.takeOver.label"), JBScrollPane(area), true)
            .panel

        override fun getPreferredFocusedComponent(): JComponent = area
    }

    private companion object {
        val LOG = logger<AgentDetailPanel>()
        const val EMPTY = "empty"
        const val AGENT = "agent"
        const val MAX_FILES = 20
        const val NO_RESULT = -32017
        val THROTTLE = 250.milliseconds
        val REDRAW = 100.milliseconds

        /** `agent.endSession` waits up to 2 × 5 s; Take over that plus the new agent's start. */
        val END_TIMEOUT = 30.seconds
        val TAKE_OVER_TIMEOUT = 60.seconds
    }
}

/**
 * Scrolls [view] (the approval cards) vertically, at most [MAX_SHARE] of [availableHeight] (the agent view's height;
 * by default the parent's), never capped below [MIN_HEIGHT], and only as tall as the cards need. Its maximum size is
 * its preferred size, so a vertical box layout doesn't stretch it either.
 */
internal class CardsScrollPane(
    view: JComponent,
    private val availableHeight: CardsScrollPane.() -> Int = { parent?.height ?: 0 },
) : JBScrollPane(view, VERTICAL_SCROLLBAR_AS_NEEDED, HORIZONTAL_SCROLLBAR_NEVER) {
    init {
        border = JBUI.Borders.empty()
        viewportBorder = null
    }

    override fun getPreferredSize(): Dimension {
        val p = super.getPreferredSize()
        val cap = maxOf(JBUI.scale(MIN_HEIGHT), (availableHeight() * MAX_SHARE).toInt())
        return Dimension(p.width, minOf(p.height, cap))
    }

    override fun getMaximumSize(): Dimension = Dimension(Int.MAX_VALUE, preferredSize.height)

    private companion object {
        const val MAX_SHARE = 0.4
        const val MIN_HEIGHT = 120
    }
}
