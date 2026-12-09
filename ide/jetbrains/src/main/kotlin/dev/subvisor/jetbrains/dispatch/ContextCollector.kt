package dev.subvisor.jetbrains.dispatch

import com.intellij.analysis.problemsView.FileProblem
import com.intellij.analysis.problemsView.Problem
import com.intellij.codeInsight.daemon.impl.DaemonCodeAnalyzerEx
import com.intellij.lang.annotation.HighlightSeverity
import com.intellij.openapi.application.ApplicationManager
import com.intellij.openapi.editor.Document
import com.intellij.openapi.editor.Editor
import com.intellij.openapi.extensions.ExtensionPointName
import com.intellij.openapi.fileEditor.FileDocumentManager
import com.intellij.openapi.project.Project
import com.intellij.openapi.vfs.VirtualFile
import dev.subvisor.protocol.Diagnostic
import dev.subvisor.protocol.DispatchContext
import dev.subvisor.protocol.Selection
import java.nio.file.InvalidPathException
import java.nio.file.Path

/**
 * Git facts for *Send to Subvisor…*. Implemented by [GitBranch], registered in `subvisor-git.xml`, which is loaded only when
 * Git4Idea is enabled; without it there is no implementation and the branch and repo root are unknown.
 */
interface SubvisorGitInfo {
    /** The current branch of the repository holding [file] (else the project's), or null (detached, no repo). */
    fun branch(project: Project, file: VirtualFile?): String?

    /** The root of the git repository holding the project's base directory, or null. */
    fun repoRoot(project: Project): String?

    companion object {
        val EP: ExtensionPointName<SubvisorGitInfo> = ExtensionPointName.create("dev.subvisor.jetbrains.gitInfo")

        fun branch(project: Project, file: VirtualFile?): String? = EP.extensionList.firstNotNullOfOrNull { it.branch(project, file) }

        fun repoRoot(project: Project): String? = EP.extensionList.firstNotNullOfOrNull { it.repoRoot(project) }
    }
}

/** The IDE context sent with `task.dispatch`: file, selection, the file's errors and warnings, and the branch. */
object ContextCollector {
    const val MAX_DIAGNOSTICS = 50

    /**
     * Longer selections are cut (and `endLine` follows the cut): the daemon drops any message over 1 MiB, and with it the
     * connection. 100,000 characters stay well under that even when JSON-escaped.
     */
    const val MAX_SELECTION_CHARS = 100_000

    /**
     * Collects the context for [file] (or [problem]'s file, or [editor]'s). The selection is taken from [editor] only
     * when it shows that file. Diagnostics come from the file's current highlighting (only open files have any), plus
     * [problem] itself. Lines are 1-based. Call in a read action, off the EDT.
     *
     * `file` is relative to [cwd], the `task.dispatch` cwd (absolute when outside it). For a worktree agent the
     * daemon runs the agent at the same place inside its worktree, so the relative path names the worktree's copy.
     */
    fun collect(project: Project, editor: Editor?, file: VirtualFile?, problem: Problem?, cwd: String?): DispatchContext {
        ApplicationManager.getApplication().assertReadAccessAllowed()
        val liveEditor = editor?.takeIf { !it.isDisposed }
        val editorFile = liveEditor?.let { FileDocumentManager.getInstance().getFile(it.document) }
        val target = target(editor, file, problem)
        val document = target?.takeIf { it.isValid && !it.isDirectory }?.let { FileDocumentManager.getInstance().getCachedDocument(it) }

        val selection = liveEditor?.takeIf { target != null && editorFile == target }?.let { selection(it) }
        val highlights = document?.let { highlights(project, it) }.orEmpty()
        val diagnostics = listOfNotNull(problem?.let { problemDiagnostic(it, target, document, highlights) }) + highlights
        return DispatchContext(
            branch = SubvisorGitInfo.branch(project, target),
            diagnostics = limit(diagnostics),
            file = target?.let { relativePath(cwd, it.path) },
            selection = selection,
        )
    }

    /** The file the context is about: [problem]'s, else [file], else the one [editor] shows. */
    fun target(editor: Editor?, file: VirtualFile?, problem: Problem?): VirtualFile? =
        (problem as? FileProblem)?.file ?: file ?: editor?.takeIf { !it.isDisposed }?.let { FileDocumentManager.getInstance().getFile(it.document) }

    /**
     * Saves the [target]'s unsaved changes: the agent reads the file from disk, and the selection's lines and the
     * diagnostics refer to the document. EDT (write-safe context), before [collect].
     */
    fun saveTarget(editor: Editor?, file: VirtualFile?, problem: Problem?) {
        val target = target(editor, file, problem)?.takeIf { it.isValid && !it.isDirectory } ?: return
        val fdm = FileDocumentManager.getInstance()
        fdm.getCachedDocument(target)?.takeIf { fdm.isDocumentUnsaved(it) }?.let(fdm::saveDocument)
    }

    /** Errors first, then warnings, each by line; duplicates dropped; at most [MAX_DIAGNOSTICS]. */
    fun limit(diagnostics: List<Diagnostic>): List<Diagnostic> = diagnostics
        .distinct()
        .sortedWith(compareBy<Diagnostic> { if (it.severity == ERROR) 0 else 1 }.thenBy { it.line })
        .take(MAX_DIAGNOSTICS)

    /** [path] relative to [base] (`.` for [base] itself); absolute when outside it or without a base. */
    fun relativePath(base: String?, path: String): String {
        if (base.isNullOrEmpty()) return path
        return try {
            val b = Path.of(base).normalize()
            val p = Path.of(path).normalize()
            if (!p.startsWith(b)) path else b.relativize(p).toString().ifEmpty { "." }.replace('\\', '/')
        } catch (_: InvalidPathException) {
            path
        }
    }

    private fun selection(editor: Editor): Selection? {
        val model = editor.selectionModel
        if (!model.hasSelection()) return null
        val doc = editor.document
        val start = model.selectionStart
        val end = minOf(model.selectionEnd, start + MAX_SELECTION_CHARS)
        val text = doc.charsSequence.subSequence(start, end).toString()
        if (text.isBlank()) return null
        // A selection that ends at the start of a line (a whole-line selection) doesn't include that line.
        val lastChar = if (end > start && end == doc.getLineStartOffset(doc.getLineNumber(end))) end - 1 else end
        return Selection(
            endLine = doc.getLineNumber(lastChar).toLong() + 1,
            startLine = doc.getLineNumber(start).toLong() + 1,
            text = text,
        )
    }

    /**
     * The file's current errors and warnings. Same as `DaemonCodeAnalyzerImpl.getHighlights(document, WARNING,
     * project)`, which is internal API (the Plugin Verifier fails on it); this is the public method it delegates to.
     */
    private fun highlights(project: Project, document: Document): List<Diagnostic> {
        val out = mutableListOf<Diagnostic>()
        DaemonCodeAnalyzerEx.processHighlights(document, project, HighlightSeverity.WARNING, 0, document.textLength) { info ->
            val message = info.description?.takeIf { it.isNotBlank() }
            if (message != null) {
                val offset = info.startOffset.coerceIn(0, document.textLength)
                out += Diagnostic(
                    line = document.getLineNumber(offset).toLong() + 1,
                    message = message,
                    severity = severity(info.severity),
                )
            }
            true
        }
        return out
    }

    /**
     * The problem picked in the Problems view. A problem from the file's highlighting has that highlight's severity;
     * the others (e.g. the Project Errors tab, which lists compiler errors) count as errors.
     */
    private fun problemDiagnostic(problem: Problem, file: VirtualFile?, document: Document?, highlights: List<Diagnostic>): Diagnostic? {
        val fp = problem as? FileProblem ?: return null
        if (fp.file != file || fp.line < 0) return null
        if (document != null && fp.line >= document.lineCount) return null
        // `text` is the plain one-line message; `description` may be the HTML tooltip.
        val message = problem.text.takeIf { it.isNotBlank() } ?: return null
        val line = fp.line.toLong() + 1
        val severity = highlights.firstOrNull { it.line == line && it.message == message }?.severity ?: ERROR
        return Diagnostic(line = line, message = message, severity = severity)
    }

    private fun severity(s: HighlightSeverity) = if (s >= HighlightSeverity.ERROR) ERROR else WARNING

    private const val ERROR = "error"
    private const val WARNING = "warning"
}
