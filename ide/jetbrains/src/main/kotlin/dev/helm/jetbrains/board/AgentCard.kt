package dev.helm.jetbrains.board

import com.intellij.ui.JBColor
import com.intellij.ui.components.JBLabel
import com.intellij.util.ui.JBFont
import com.intellij.util.ui.JBUI
import com.intellij.util.ui.UIUtil
import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.daemon.TERMINAL_STATES
import dev.helm.jetbrains.toolwindow.AgentActions
import dev.helm.jetbrains.toolwindow.AgentActions.Action
import dev.helm.jetbrains.toolwindow.displayTitle
import dev.helm.jetbrains.toolwindow.hasResult
import dev.helm.jetbrains.toolwindow.isPausing
import dev.helm.jetbrains.toolwindow.pauseLeft
import dev.helm.jetbrains.toolwindow.relativeTime
import dev.helm.jetbrains.toolwindow.stateIcon
import dev.helm.jetbrains.toolwindow.toolCallsOrZero
import dev.helm.protocol.AgentState
import dev.helm.protocol.AgentSummary
import java.awt.BorderLayout
import java.awt.FlowLayout
import java.time.Instant
import java.time.format.DateTimeParseException
import javax.swing.BorderFactory
import javax.swing.BoxLayout
import javax.swing.JButton
import javax.swing.JComponent
import javax.swing.JPanel

/** What a card's buttons do. *Open* and *Result* show the agent in the board's detail pane. */
internal enum class CardButton { Pause, Resume, Stop, Open, Result, Copy }

/** A card's buttons: the subagent's own [AgentActions.available], plus *Open* (until there is a result) and *Copy*. */
internal fun cardButtons(a: AgentSummary): List<CardButton> {
    val available = AgentActions.available(a)
    return buildList {
        if (Action.Pause in available) add(CardButton.Pause)
        if (Action.Resume in available) add(CardButton.Resume)
        if (Action.Stop in available) add(CardButton.Stop)
        if (Action.ViewResult in available) {
            add(CardButton.Result)
            add(CardButton.Copy)
        } else {
            add(CardButton.Open)
        }
    }
}

/** The text on a card. [badge] is `⚠ {n}` while approvals wait on the agent. */
internal data class CardText(val title: String, val parent: String?, val status: String, val activity: String, val badge: String?)

/**
 * [resultLine] is the agent's result, once fetched (its first non-blank line shows on a finished card);
 * [parentTitle] is set for a subagent of another subagent.
 */
internal fun cardText(a: AgentSummary, parentTitle: String?, resultLine: String?, now: Instant): CardText {
    val finished = a.state in TERMINAL_STATES
    val status = when {
        a.isPausing -> HelmBundle.message("subagent.pausing")
        a.state == AgentState.Paused -> pauseLeft(a, now) ?: HelmBundle.message("board.card.paused")
        else -> {
            val tools = a.toolCallsOrZero
            listOfNotNull(
                a.model?.takeIf { it.isNotBlank() },
                elapsed(a, if (finished) instantOrNull(a.lastActivity) ?: now else now),
                HelmBundle.message(if (tools == 1L) "subagent.tools.one" else "subagent.tools.many", tools.toString()),
            ).joinToString(" · ")
        }
    }
    val tool = a.currentTool?.takeIf { it.isNotBlank() }
    val activity = when {
        finished -> resultLine?.lineSequence()?.map { it.trim() }?.firstOrNull { it.isNotEmpty() }.orEmpty()
        tool == null -> ""
        a.state == AgentState.Paused -> HelmBundle.message("board.card.heldBefore", tool)
        else -> HelmBundle.message("board.card.tool", tool)
    }
    return CardText(
        displayTitle(a),
        parentTitle?.let { HelmBundle.message("board.card.parent", it) },
        status,
        activity,
        a.pendingApprovals.takeIf { it > 0 }?.let { HelmBundle.message("board.card.approvals", it.toString()) },
    )
}

private fun elapsed(a: AgentSummary, until: Instant): String? = a.startedAt?.let { relativeTime(it, until) }?.ifEmpty { null }

private fun instantOrNull(ts: String): Instant? = try {
    Instant.parse(ts)
} catch (_: DateTimeParseException) {
    null
}

/**
 * One agent as a card: state icon and description, `{model} · {elapsed} · {n} tools`, one line of what it does, and
 * its buttons. Reused across updates for the same agent; [onButton] gets the click with the agent as last updated. EDT.
 */
internal class AgentCard(private val onButton: (CardButton, AgentSummary) -> Unit) {
    var agent: AgentSummary? = null
        private set

    /** The title as shown (tests). */
    val title: String get() = titleLabel.text

    private val titleLabel = JBLabel().apply { font = JBFont.label().asBold() }
    private val badge = JBLabel().apply {
        font = JBFont.label().asBold()
        isVisible = false
    }
    private val parentLabel = secondary().apply { isVisible = false }
    private val statusLabel = secondary()
    private val activityLabel = secondary()
    private val buttonRow = JPanel(FlowLayout(FlowLayout.LEFT, JBUI.scale(4), 0)).apply { isOpaque = false }
    private var shownButtons: List<CardButton> = emptyList()

    val component: JComponent = JPanel().apply {
        layout = BoxLayout(this, BoxLayout.Y_AXIS)
        border = BorderFactory.createCompoundBorder(
            BorderFactory.createLineBorder(JBColor.border()),
            JBUI.Borders.empty(6, 8),
        )
        add(JPanel(BorderLayout(JBUI.scale(6), 0)).apply {
            isOpaque = false
            add(titleLabel, BorderLayout.CENTER)
            add(badge, BorderLayout.EAST)
        })
        listOf(parentLabel, statusLabel, activityLabel, buttonRow).forEach { add(it) }
        components.forEach { (it as JComponent).alignmentX = JComponent.LEFT_ALIGNMENT }
    }

    fun update(a: AgentSummary, parentTitle: String?, resultLine: String?, connected: Boolean, now: Instant) {
        agent = a
        val text = cardText(a, parentTitle, resultLine, now)
        titleLabel.icon = stateIcon(a)
        titleLabel.text = text.title
        titleLabel.toolTipText = text.title
        badge.text = text.badge.orEmpty()
        badge.isVisible = text.badge != null
        parentLabel.text = text.parent.orEmpty()
        parentLabel.isVisible = text.parent != null
        statusLabel.text = text.status
        activityLabel.text = text.activity
        activityLabel.toolTipText = text.activity.ifEmpty { null }
        activityLabel.isVisible = text.activity.isNotEmpty()
        val buttons = cardButtons(a)
        if (buttons != shownButtons) {
            shownButtons = buttons
            buttonRow.removeAll()
            buttons.forEach { kind ->
                buttonRow.add(JButton(label(kind)).apply { addActionListener { agent?.let { onButton(kind, it) } } })
            }
            buttonRow.revalidate()
        }
        buttonRow.components.forEach { it.isEnabled = connected }
        component.revalidate()
        component.repaint()
    }

    private fun secondary() = JBLabel().apply { foreground = UIUtil.getContextHelpForeground() }

    private fun label(kind: CardButton): String = HelmBundle.message(
        when (kind) {
            CardButton.Pause -> "action.pause"
            CardButton.Resume -> "action.resume"
            CardButton.Stop -> "board.card.stop"
            CardButton.Open -> "board.card.open"
            CardButton.Result -> "board.card.result"
            CardButton.Copy -> "result.copy"
        },
    )
}
