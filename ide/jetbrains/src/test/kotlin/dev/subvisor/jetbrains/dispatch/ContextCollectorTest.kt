package dev.subvisor.jetbrains.dispatch

import com.intellij.analysis.problemsView.FileProblem
import com.intellij.analysis.problemsView.ProblemsProvider
import com.intellij.openapi.application.ApplicationManager
import com.intellij.openapi.application.runReadAction
import com.intellij.openapi.project.Project
import com.intellij.openapi.vfs.VirtualFile
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import dev.subvisor.protocol.DispatchContext
import dev.subvisor.protocol.Diagnostic
import dev.subvisor.protocol.Selection
import java.util.concurrent.TimeUnit

/** What *Send to Subvisor…* collects from the editor, the file's highlighting and the Problems view. */
class ContextCollectorTest : BasePlatformTestCase() {
    private val text = "one\ntwo\nthree\nfour\nfive\n"

    /** In a read action on a pooled thread, as the action does. */
    private fun collect(problem: FileProblem? = null, cwd: String? = project.basePath): DispatchContext {
        val editor = myFixture.editor
        val file = myFixture.file.virtualFile
        return ApplicationManager.getApplication().executeOnPooledThread<DispatchContext> {
            runReadAction { ContextCollector.collect(project, editor, file, problem, cwd) }
        }.get(30, TimeUnit.SECONDS)
    }

    /** The agent reads the file from disk: Send to Subvisor saves the target's unsaved changes first (on the EDT). */
    fun test_target_document_is_saved_before_collecting() {
        myFixture.configureByText("Notes.txt", text)
        val document = myFixture.editor.document
        com.intellij.openapi.command.WriteCommandAction.runWriteCommandAction(project) { document.insertString(0, "zero\n") }
        val fdm = com.intellij.openapi.fileEditor.FileDocumentManager.getInstance()
        assertTrue(fdm.isDocumentUnsaved(document))

        ContextCollector.saveTarget(myFixture.editor, myFixture.file.virtualFile, null)

        assertFalse(fdm.isDocumentUnsaved(document))
        assertEquals("zero\n" + text, String(myFixture.file.virtualFile.contentsToByteArray()))
    }

    /** `file` is relative to the dispatch `cwd`, which the daemon maps into a worktree agent's worktree. */
    fun test_file_is_relative_to_the_dispatch_cwd() {
        myFixture.configureByText("Notes.txt", text)
        val path = myFixture.file.virtualFile.path
        val dir = path.substringBeforeLast('/')

        assertEquals("Notes.txt", collect(cwd = dir).file)
        assertEquals(dir.substringAfterLast('/') + "/Notes.txt", collect(cwd = dir.substringBeforeLast('/').ifEmpty { "/" }).file)
        assertEquals("outside the cwd: absolute", path, collect(cwd = "/elsewhere").file)
    }

    private fun lineStart(line: Int) = myFixture.editor.document.getLineStartOffset(line)
    private fun lineEnd(line: Int) = myFixture.editor.document.getLineEndOffset(line)

    fun test_collects_selection_lines() {
        myFixture.configureByText("Notes.txt", text)
        myFixture.editor.selectionModel.setSelection(lineStart(1), lineEnd(3))

        val ctx = collect()

        assertEquals(Selection(endLine = 4, startLine = 2, text = "two\nthree\nfour"), ctx.selection)
        assertTrue(ctx.file, ctx.file!!.endsWith("Notes.txt"))
    }

    fun test_selection_ending_at_a_line_start_does_not_count_that_line() {
        myFixture.configureByText("Notes.txt", text)
        // Lines 2–4 selected whole (as a line selection does): the selection ends at the start of line 5.
        myFixture.editor.selectionModel.setSelection(lineStart(1), lineStart(4))

        assertEquals(Selection(endLine = 4, startLine = 2, text = "two\nthree\nfour\n"), collect().selection)
    }

    fun test_long_selection_is_cut() {
        val line = "x".repeat(99) + "\n" // 100 characters a line
        myFixture.configureByText("Big.txt", line.repeat(2000))
        myFixture.editor.selectionModel.setSelection(lineStart(10), lineStart(1500))

        val s = collect().selection!!

        assertEquals(ContextCollector.MAX_SELECTION_CHARS, s.text.length)
        assertEquals(11L, s.startLine)
        assertEquals("ends where the text was cut", 10L + ContextCollector.MAX_SELECTION_CHARS / 100, s.endLine)
    }

    fun test_no_selection_when_empty_or_blank() {
        myFixture.configureByText("Notes.txt", "a\n   \nb\n")
        assertNull(collect().selection)
        myFixture.editor.selectionModel.setSelection(lineStart(1), lineEnd(1))
        assertNull("whitespace only", collect().selection)
    }

    fun test_collects_error_diagnostics() {
        myFixture.configureByText("Broken.java", "class Broken {\n    void f() {\n        int x = ;\n    }\n}\n")
        myFixture.doHighlighting()

        val diagnostics = collect().diagnostics.orEmpty()

        val errors = diagnostics.filter { it.severity == "error" }
        assertTrue("an error is collected: $diagnostics", errors.isNotEmpty())
        assertTrue("on line 3 (1-based): $errors", errors.any { it.line == 3L && it.message.isNotBlank() })
        assertTrue(diagnostics.all { it.severity == "error" || it.severity == "warning" })
    }

    fun test_problem_from_the_problems_view_is_included() {
        myFixture.configureByText("Notes.txt", text)
        val file = myFixture.file.virtualFile
        val problem = FakeProblem(project, file, line = 2, text = "Unresolved reference: foo")

        val ctx = runReadAction { ContextCollector.collect(project, null, null, problem, project.basePath) }

        assertTrue(ctx.file!!.endsWith("Notes.txt"))
        assertEquals(listOf(Diagnostic(line = 3, message = "Unresolved reference: foo", severity = "error")), ctx.diagnostics)
    }

    fun test_diagnostics_keep_errors_first_and_at_most_50() {
        val warnings = (1..40).map { Diagnostic(line = it.toLong(), message = "w$it", severity = "warning") }
        val errors = (41..60).map { Diagnostic(line = it.toLong(), message = "e$it", severity = "error") }

        val kept = ContextCollector.limit(warnings + errors + errors.first())

        assertEquals(50, kept.size)
        assertEquals("every error kept, once, first", errors, kept.take(20))
        assertEquals(warnings.take(30), kept.drop(20))
    }

    fun test_relative_path() {
        assertEquals("src/A.kt", ContextCollector.relativePath("/p/app", "/p/app/src/A.kt"))
        assertEquals(".", ContextCollector.relativePath("/p/app", "/p/app"))
        assertEquals("outside the project: absolute", "/p/other/A.kt", ContextCollector.relativePath("/p/app", "/p/other/A.kt"))
        assertEquals("/p/app2/A.kt", ContextCollector.relativePath("/p/app", "/p/app2/A.kt"))
        assertEquals("/x/A.kt", ContextCollector.relativePath(null, "/x/A.kt"))
    }

    fun test_no_file_no_editor() {
        val ctx = runReadAction { ContextCollector.collect(project, null, null, null, project.basePath) }
        assertNull(ctx.file)
        assertNull(ctx.selection)
        assertEquals(emptyList<Diagnostic>(), ctx.diagnostics)
    }

    private class FakeProblem(
        project: Project,
        override val file: VirtualFile,
        override val line: Int,
        override val text: String,
    ) : FileProblem {
        override val provider: ProblemsProvider = object : ProblemsProvider {
            override val project: Project = project
            override fun dispose() {}
        }
    }
}
