package dev.helm.jetbrains.toolwindow

import com.intellij.openapi.ide.CopyPasteManager
import com.intellij.openapi.util.Disposer
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import java.awt.datatransfer.DataFlavor

class ResultViewTest : BasePlatformTestCase() {
    fun testResultViewCopyPutsTextOnClipboard() {
        val view = ResultView().also { Disposer.register(testRootDisposable, it) }
        view.show("## Findings\n\n- one\n- two")
        view.copy()
        assertEquals("## Findings\n\n- one\n- two", CopyPasteManager.getInstance().getContents<String>(DataFlavor.stringFlavor))
    }

    fun testOpenInEditorFileIsReadOnlyMd() {
        val file = resultFile("Find the callers", "# Result")
        assertEquals("Find the callers.md", file.name)
        assertFalse(file.isWritable)
        assertEquals("# Result", String(file.contentsToByteArray(), Charsets.UTF_8))
    }

    fun testSanitizedFileName() {
        assertEquals("a_b_c_d.md", resultFileName("a/b\\c:d"))
        assertEquals("Fix bug 12 in v1.2-x_y.md", resultFileName("Fix bug 12 in v1.2-x_y"))
        assertEquals("result.md", resultFileName("   "))
        assertEquals("_.md", resultFileName("é"))
        val long = resultFileName("x".repeat(200))
        assertEquals("x".repeat(60) + ".md", long)
    }

    fun testMarkdownRendersToHtmlWithoutRemoteLoads() {
        val html = MarkdownHtml.render("# Title\n\n**bold** ![x](http://example.invalid/a.png) <img src=\"http://example.invalid/b.png\">")!!
        assertTrue(html, html.contains("<h1") && html.contains("<strong>"))
        assertFalse(html, html.contains("<img"))
        val view = ResultView().also { Disposer.register(testRootDisposable, it) }
        view.show("# Title")
        assertTrue(view.showsHtml)
    }
}
