package dev.subvisor.jetbrains.approvals

import com.intellij.diff.DiffContentFactory
import com.intellij.diff.DiffManager
import com.intellij.diff.requests.SimpleDiffRequest
import com.intellij.openapi.application.EDT
import com.intellij.openapi.application.ModalityState
import com.intellij.openapi.application.asContextElement
import com.intellij.openapi.components.service
import com.intellij.openapi.diagnostic.ControlFlowException
import com.intellij.openapi.diagnostic.logger
import com.intellij.openapi.fileEditor.FileDocumentManager
import com.intellij.openapi.fileTypes.FileTypeManager
import com.intellij.openapi.project.Project
import com.intellij.openapi.ui.Messages
import com.intellij.openapi.util.text.StringUtil
import com.intellij.openapi.vfs.LocalFileSystem
import com.intellij.ui.JBColor
import com.intellij.ui.components.JBLabel
import com.intellij.ui.components.JBScrollPane
import com.intellij.ui.components.JBTextArea
import com.intellij.util.ui.JBFont
import com.intellij.util.ui.JBUI
import com.intellij.util.ui.NamedColorUtil
import com.intellij.util.ui.UIUtil
import dev.subvisor.jetbrains.SubvisorBundle
import dev.subvisor.jetbrains.rpc.SubvisorConnection
import dev.subvisor.jetbrains.toolwindow.SubvisorProjectScope
import dev.subvisor.jetbrains.toolwindow.str
import dev.subvisor.jetbrains.toolwindow.summarizeArgs
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.Approval
import dev.subvisor.protocol.ApprovalDecision
import java.awt.BorderLayout
import java.awt.FlowLayout
import java.awt.Font
import java.nio.file.InvalidPathException
import java.nio.file.Path
import javax.swing.BoxLayout
import javax.swing.JButton
import javax.swing.JComponent
import javax.swing.JPanel
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject

/** A card's text: "<tool> · <agent>", then what it acts on (path, command, …) and, for `Bash`, its description. */
internal data class CardText(val title: String, val target: String, val detail: String?)

internal fun cardText(a: Approval, agentTitle: String): CardText {
    val input = a.toolInput as? JsonObject
    val title = SubvisorBundle.message("approval.card.title", a.toolName, agentTitle)
    return if (a.toolName == "Bash") {
        CardText(title, input.str("command").orEmpty(), input.str("description"))
    } else {
        val target = input.str("file_path") ?: input.str("notebook_path") ?: a.filePath ?: summarizeArgs(a.toolInput)
        CardText(title, target, null)
    }
}

/**
 * One line on each card saying what happens if nobody answers here, which differs by origin (spec §5.4): a Subvisor-run
 * agent waits; a terminal session falls back to its terminal prompt after the daemon's IDE-first timeout
 * ([timeoutSecs], `settings.terminalApprovalTimeoutSecs`; null when unknown, 0 when it doesn't wait at all).
 */
internal fun originHint(origin: AgentOrigin, timeoutSecs: Long?): String = when {
    origin == AgentOrigin.Subvisor -> SubvisorBundle.message("approval.hint.subvisor")
    timeoutSecs == null -> SubvisorBundle.message("approval.hint.terminal.unknown")
    timeoutSecs <= 0 -> SubvisorBundle.message("approval.hint.terminal.off")
    else -> SubvisorBundle.message("approval.hint.terminal", timeoutSecs.toString())
}

/**
 * Before allowing an edit tool (`Edit`, `MultiEdit`, `Write`, `NotebookEdit`), saves the file's unsaved changes:
 * Claude Code edits the file on disk, and would otherwise edit (and the IDE then reload over) something other than
 * what the developer sees. Relative paths resolve against [cwd], the agent's. Returns whether it saved. EDT; looks the
 * file up in the VFS only (no refresh): a file that isn't loaded has no document to save.
 */
internal fun saveEditedFile(approval: Approval, cwd: String?): Boolean {
    if (approval.toolName !in EDIT_TOOLS) return false
    val input = approval.toolInput as? JsonObject
    val raw = approval.filePath ?: input.str("file_path") ?: input.str("notebook_path") ?: return false
    val path = resolvePath(raw, cwd) ?: return false
    val file = LocalFileSystem.getInstance().findFileByNioFile(path) ?: return false
    val fdm = FileDocumentManager.getInstance()
    val document = fdm.getCachedDocument(file)?.takeIf { fdm.isDocumentUnsaved(it) } ?: return false
    fdm.saveDocument(document)
    return true
}

private val EDIT_TOOLS = setOf("Edit", "MultiEdit", "Write", "NotebookEdit")

private val LOG = logger<ApprovalCard>()

/** How a card answers: [answer] in production; tests pass their own. */
internal typealias Answer = (project: Project, approvalId: String, decision: ApprovalDecision, message: String?, onOutcome: (RespondOutcome) -> Unit) -> Unit

/**
 * Answers [approvalId] through [ApprovalCards] on the project's scope (so it isn't cancelled with a tool window), then
 * calls [onOutcome] on the EDT unless the project is gone.
 */
internal fun answer(
    project: Project,
    approvalId: String,
    decision: ApprovalDecision,
    message: String? = null,
    onOutcome: (RespondOutcome) -> Unit = {},
) {
    if (decision == ApprovalDecision.Allow) {
        val connection = service<SubvisorConnection>()
        connection.approvals.value[approvalId]?.let { a ->
            // Best effort: a file that can't be saved must not keep the answer from going out.
            try {
                saveEditedFile(a, connection.agents.value[a.agentId]?.cwd?.ifEmpty { null })
            } catch (e: Exception) {
                if (e is ControlFlowException) throw e
                LOG.warn("cannot save ${a.filePath} before approving", e)
            }
        }
    }
    project.service<SubvisorProjectScope>().cs.launch {
        val outcome = service<ApprovalCards>().respond(approvalId, decision, message)
        withContext(Dispatchers.EDT + ModalityState.nonModal().asContextElement()) {
            if (!project.isDisposed) onOutcome(outcome)
        }
    }
}

/**
 * One approval card in the agent detail panel: what the agent asks for, the raw input when there is no diff
 * (with "could not preview: …" when there should have been one), and View Diff, Approve and Reject….
 *
 * EDT-confined. The preview is computed off the EDT on [scope] (the tool window's), from the approval in
 * `SubvisorConnection.approvals` and the file on disk; again on View Diff, so the diff shows the file as it is then.
 */
internal class ApprovalCard(
    private val project: Project,
    private val scope: CoroutineScope,
    model: CardModel,
    private val send: Answer = ::answer,
) {
    private var model: CardModel = model
    private var agentTitle = ""
    private var cwd: String? = null
    private var preview: PreviewResult? = null
    private var previewJob: Job? = null

    /** View Diff was clicked: show the diff when the preview being computed is ready (whichever reload that is). */
    private var diffRequested = false

    private val title = JBLabel().apply { font = JBFont.label().asBold() }
    private val target = JBLabel().apply { font = monospaced() }
    private val detail = JBLabel().apply { foreground = UIUtil.getContextHelpForeground() }
    internal val hint = JBLabel().apply { foreground = UIUtil.getContextHelpForeground() }
    private val reason = JBLabel().apply { foreground = NamedColorUtil.getErrorForeground() }
    private val raw = JBTextArea().apply {
        isEditable = false
        lineWrap = true
        font = monospaced()
        rows = RAW_ROWS
    }
    private val rawPane = JBScrollPane(raw).apply { isVisible = false }
    private val status = JBLabel()
    internal val maskedNote = JBLabel(SubvisorBundle.message("approval.card.maskedInput")).apply {
        foreground = UIUtil.getContextHelpForeground()
        isVisible = false
    }

    private val viewDiff = JButton(SubvisorBundle.message("approval.card.viewDiff")).apply {
        isVisible = false
        addActionListener { viewDiff() }
    }
    internal val approve = JButton(SubvisorBundle.message("approval.card.approve")).apply { addActionListener { approve() } }
    internal val reject = JButton(SubvisorBundle.message("approval.card.reject")).apply { addActionListener { reject() } }

    val component: JComponent = JPanel(BorderLayout()).apply {
        border = JBUI.Borders.compound(
            JBUI.Borders.emptyBottom(4),
            JBUI.Borders.compound(JBUI.Borders.customLine(JBColor.border(), 1), JBUI.Borders.empty(6, 8)),
        )
        val text = JPanel().apply {
            layout = BoxLayout(this, BoxLayout.Y_AXIS)
            isOpaque = false
            listOf(title, target, detail, hint, maskedNote, reason, rawPane).forEach {
                it.alignmentX = JComponent.LEFT_ALIGNMENT
                add(it)
            }
        }
        val buttons = JPanel(FlowLayout(FlowLayout.LEFT, JBUI.scale(4), 0)).apply {
            isOpaque = false
            border = JBUI.Borders.emptyTop(4)
            listOf(viewDiff, approve, reject, status).forEach { add(it) }
        }
        add(text, BorderLayout.CENTER)
        add(buttons, BorderLayout.SOUTH)
    }

    val approvalId: String get() = model.approval.approvalId

    /**
     * Shows [m]; recomputes the preview when the approval itself changed (e.g. its input upgraded from
     * `approvals.list`). [timeoutSecs]: the daemon's terminal approval timeout, for [originHint].
     */
    fun update(m: CardModel, agentTitle: String, cwd: String?, timeoutSecs: Long? = null) {
        val reload = preview == null || m.approval != model.approval || cwd != this.cwd
        model = m
        this.agentTitle = agentTitle
        this.cwd = cwd
        val t = cardText(m.approval, agentTitle)
        title.text = t.title
        target.text = t.target.lineSequence().first().let { if (it.length > TARGET_MAX) it.take(TARGET_MAX - 1) + "…" else it }
        target.toolTipText = t.target.takeIf { it.isNotEmpty() }
        detail.text = t.detail.orEmpty()
        detail.isVisible = !t.detail.isNullOrEmpty()
        hint.text = originHint(m.approval.origin, timeoutSecs)
        maskedNote.isVisible = m.inputMasked
        renderStatus()
        if (reload) refreshPreview()
    }

    private fun renderStatus() {
        approve.isEnabled = model.canApprove
        reject.isEnabled = model.actionable
        val s = model.status
        status.foreground = if (s is CardStatus.Failed) NamedColorUtil.getErrorForeground() else UIUtil.getContextHelpForeground()
        status.text = when (s) {
            CardStatus.Pending -> if (model.inputReady) "" else SubvisorBundle.message("approval.card.loadingInput")
            CardStatus.Sending -> SubvisorBundle.message("approval.card.sending")
            CardStatus.AlreadyAnswered -> SubvisorBundle.message("approval.card.alreadyAnswered")
            CardStatus.NoLongerPending -> SubvisorBundle.message("approval.card.noLongerPending")
            CardStatus.AnswerInTerminal -> SubvisorBundle.message("approval.card.answerInTerminal")
            is CardStatus.Failed -> SubvisorBundle.message("approval.card.failed", s.reason)
        }
    }

    /** Recomputes the preview; a newer reload replaces an older one, and a pending View Diff waits for the newest. */
    private fun refreshPreview() {
        previewJob?.cancel()
        val approval = model.approval
        val dir = cwd
        previewJob = scope.launch(Dispatchers.IO) {
            val p = loadPreview(approval, dir)
            withContext(Dispatchers.EDT) {
                if (approval != model.approval) return@withContext // a reload for the new one is on its way
                showPreview(p)
                if (diffRequested) {
                    diffRequested = false
                    if (p is PreviewResult.Diff) showDiff(p)
                }
            }
        }
    }

    private fun showPreview(p: PreviewResult) {
        preview = p
        val diff = p is PreviewResult.Diff
        viewDiff.isVisible = diff
        val why = (p as? PreviewResult.Raw)?.reason.orEmpty()
        reason.text = why
        reason.isVisible = why.isNotEmpty()
        // Bash shows its command and description already; other tools without a diff show their input.
        val showRaw = !diff && (why.isNotEmpty() || model.approval.toolName != "Bash")
        raw.text = if (showRaw) rawInput(model.approval.toolInput) else ""
        raw.caretPosition = 0
        rawPane.isVisible = showRaw && raw.text.isNotEmpty()
        component.revalidate()
        component.repaint()
    }

    private fun viewDiff() {
        // Re-read the file: it may have changed since the card was built.
        diffRequested = true
        refreshPreview()
    }

    private fun showDiff(d: PreviewResult.Diff) {
        if (project.isDisposed) return
        val name = fileName(d.path)
        val type = FileTypeManager.getInstance().getFileTypeByFileName(name)
        val factory = DiffContentFactory.getInstance()
        val request = SimpleDiffRequest(
            SubvisorBundle.message("approval.diff.title", name),
            factory.create(project, StringUtil.convertLineSeparators(d.before), type),
            factory.create(project, StringUtil.convertLineSeparators(d.after), type),
            SubvisorBundle.message("approval.diff.current"),
            SubvisorBundle.message("approval.diff.proposed", agentTitle),
        )
        DiffManager.getInstance().showDiff(project, request)
    }

    private fun approve() {
        if (!model.canApprove) return
        disable()
        send(project, approvalId, ApprovalDecision.Allow, null, ::answered)
    }

    private fun reject() {
        if (!model.actionable) return
        val id = approvalId
        val reason = Messages.showInputDialog(
            project,
            SubvisorBundle.message("approval.reject.message"),
            SubvisorBundle.message("approval.reject.title"),
            null,
            "",
            null,
        ) ?: return
        // If it was answered elsewhere while the dialog was open, ApprovalCards sends nothing.
        disable()
        send(project, id, ApprovalDecision.Deny, reason.trim(), ::answered)
    }

    /** Right away on a click; the card's status (Sending, then gone, or Failed) follows from [ApprovalCards]. */
    private fun disable() {
        approve.isEnabled = false
        reject.isEnabled = false
    }

    /**
     * After an answer that didn't go through. The panel skips re-rendering a card whose model didn't change, so the
     * buttons [disable] turned off are restored here rather than waiting for a new model. EDT.
     */
    private fun answered(outcome: RespondOutcome) {
        when (outcome) {
            // The card can be answered again, whatever model the panel last rendered (it may still be Sending).
            RespondOutcome.Failed -> {
                approve.isEnabled = model.inputReady
                reject.isEnabled = true
            }
            RespondOutcome.Ignored -> renderStatus()
            // Sent: stays disabled until the card goes. Already answered / no longer pending: the card goes.
            else -> {}
        }
    }

    fun dispose() {
        previewJob?.cancel()
    }

    private companion object {
        const val RAW_ROWS = 6
        const val RAW_MAX = 4000
        const val TARGET_MAX = 160
        val PRETTY = Json { prettyPrint = true }

        fun rawInput(input: JsonElement?): String {
            if (input == null) return ""
            val s = PRETTY.encodeToString(JsonElement.serializer(), input)
            return if (s.length > RAW_MAX) s.take(RAW_MAX - 1) + "…" else s
        }

        /** Monospaced, at the (already scaled) label size. */
        fun monospaced() = Font(Font.MONOSPACED, Font.PLAIN, JBFont.label().size)

        fun fileName(path: String): String = try {
            Path.of(path).fileName?.toString() ?: path
        } catch (_: InvalidPathException) {
            path
        }
    }
}
