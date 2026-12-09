package dev.helm.jetbrains.dispatch

import com.intellij.openapi.project.Project
import com.intellij.openapi.ui.DialogWrapper
import com.intellij.openapi.ui.ValidationInfo
import com.intellij.ui.components.JBCheckBox
import com.intellij.ui.components.JBLabel
import com.intellij.ui.components.JBScrollPane
import com.intellij.ui.components.JBTextArea
import com.intellij.ui.components.JBTextField
import com.intellij.util.ui.FormBuilder
import com.intellij.util.ui.JBUI
import com.intellij.util.ui.UIUtil
import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.daemon.TERMINAL_STATES
import dev.helm.protocol.AgentOrigin
import dev.helm.protocol.AgentSummary
import dev.helm.protocol.DispatchContext
import java.nio.file.InvalidPathException
import java.nio.file.Path
import javax.swing.JComponent

/** What the developer entered in [DispatchDialog]. [model] is null for Claude Code's default. */
data class DispatchInput(val instruction: String, val model: String?, val worktree: Boolean)

/**
 * The worktree checkbox's default (design §5.7): on iff another Helm-run agent that hasn't finished works in the same
 * repository. [repoRoots] are the spellings of this project's repo root (as Git4Idea has it and with symlinks
 * resolved); empty when it isn't known to be a git repository.
 */
fun worktreeDefault(agents: Collection<AgentSummary>, repoRoots: Set<String>): Boolean {
    val roots = repoRoots.mapNotNull(::normalized).toSet()
    if (roots.isEmpty()) return false
    return agents.any { a ->
        a.origin == AgentOrigin.Helm && a.state !in TERMINAL_STATES && a.repoRoot?.let(::normalized) in roots
    }
}

private fun normalized(p: String): Path? = try {
    Path.of(p).normalize()
} catch (_: InvalidPathException) {
    null
}

/** One line for the dialog: `app/src/Main.kt · lines 3–5 · 1 error, 2 warnings · branch main`. */
fun contextSummary(ctx: DispatchContext): String {
    val parts = mutableListOf(ctx.file ?: HelmBundle.message("dispatch.context.noFile"))
    ctx.selection?.let { s ->
        parts += if (s.startLine == s.endLine) HelmBundle.message("dispatch.context.line", s.startLine.toString())
        else HelmBundle.message("dispatch.context.lines", s.startLine.toString(), s.endLine.toString())
    }
    val diagnostics = ctx.diagnostics.orEmpty()
    val errors = diagnostics.count { it.severity == "error" }
    val warnings = diagnostics.size - errors
    listOfNotNull(
        errors.takeIf { it > 0 }?.let { HelmBundle.message("dispatch.context.errors", it) },
        warnings.takeIf { it > 0 }?.let { HelmBundle.message("dispatch.context.warnings", it) },
    ).takeIf { it.isNotEmpty() }?.let { parts += it.joinToString(", ") }
    ctx.branch?.let { parts += HelmBundle.message("dispatch.context.branch", it) }
    return parts.joinToString(" · ")
}

/** *Send to Helm…*: the instruction (required), the model and the worktree checkbox. EDT. */
class DispatchDialog(
    project: Project,
    defaultModel: String,
    worktree: Boolean,
    summary: String,
) : DialogWrapper(project) {
    internal val instructionArea = JBTextArea(6, 60).apply {
        lineWrap = true
        wrapStyleWord = true
    }
    internal val modelField = JBTextField(defaultModel)
    internal val worktreeBox = JBCheckBox(HelmBundle.message("dispatch.worktree"), worktree)
    private val summaryLabel = JBLabel(summary).apply {
        foreground = UIUtil.getContextHelpForeground()
        isVisible = summary.isNotEmpty()
    }

    init {
        title = HelmBundle.message("dispatch.title")
        setOKButtonText(HelmBundle.message("dispatch.ok"))
        init()
    }

    override fun createCenterPanel(): JComponent = FormBuilder.createFormBuilder()
        .addComponent(summaryLabel)
        .addVerticalGap(JBUI.scale(4))
        .addLabeledComponent(HelmBundle.message("dispatch.instruction"), JBScrollPane(instructionArea), true)
        .addLabeledComponent(HelmBundle.message("dispatch.model"), modelField)
        .addComponent(worktreeBox)
        .panel

    override fun getPreferredFocusedComponent(): JComponent = instructionArea

    override fun doValidate(): ValidationInfo? = instructionError()?.let { ValidationInfo(it, instructionArea) }

    /** Why the input can't be sent yet, or null. */
    internal fun instructionError(): String? = when {
        instructionArea.text.isBlank() -> HelmBundle.message("dispatch.instruction.required")
        // Like the selection: a request over 1 MiB would be dropped by the daemon, with the connection.
        instructionArea.text.length > MAX_INSTRUCTION_CHARS ->
            HelmBundle.message("dispatch.instruction.tooLong", MAX_INSTRUCTION_CHARS.toString())
        else -> null
    }

    private companion object {
        const val MAX_INSTRUCTION_CHARS = ContextCollector.MAX_SELECTION_CHARS
    }

    fun input() = DispatchInput(
        instruction = instructionArea.text.trim(),
        model = modelField.text.trim().ifEmpty { null },
        worktree = worktreeBox.isSelected,
    )
}
