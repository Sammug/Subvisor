package dev.subvisor.jetbrains.toolwindow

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

    /** Without the markdown library, loading the renderer fails where it is called: the text is shown plain. */
    fun testMissingMarkdownLibraryShowsPlainText() {
        val view = ResultView(renderMarkdown = { throw NoClassDefFoundError("org/intellij/markdown/parser/MarkdownParser") })
            .also { Disposer.register(testRootDisposable, it) }
        view.show("## Findings")
        assertFalse(view.showsHtml)
        view.copy()
        assertEquals("## Findings", CopyPasteManager.getInstance().getContents<String>(DataFlavor.stringFlavor))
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

    private val tagNames = Regex("<\\s*([a-zA-Z][a-zA-Z0-9]*)")

    private fun tags(md: String) = tagNames.findAll(MarkdownHtml.render(md)!!).map { it.groupValues[1].lowercase() }.toSet()

    private val allowed = setOf("p", "h1", "h2", "ul", "ol", "li", "pre", "code", "em", "strong", "a", "table", "thead", "tbody", "tr", "th", "td", "br", "hr", "blockquote", "del", "body")

    fun testMarkdownRendersToHtml() {
        val html = MarkdownHtml.render("# Title\n\n**bold** `c`")!!
        assertTrue(html, html.contains("<h1") && html.contains("<strong>"))
        val view = ResultView().also { Disposer.register(testRootDisposable, it) }
        view.show("# Title")
        assertTrue(view.showsHtml)
    }

    fun testRawHtmlAndImagesNeverProduceLoadableMarkup() {
        val inputs = listOf(
            "<im<img>g src=\"http://evil.invalid/x?d=1\">",
            "<table background=\"http://evil.invalid/b\"><tr><td background=\"http://evil.invalid/c\">x</td></tr></table>",
            "text <span style=\"background-image:url(http://evil.invalid/d)\">x</span>",
            "<IMG SRC=\"http://evil.invalid/e\"> <ImG src='http://evil.invalid/f'>",
            "<img alt=\"a>b\" src=\"http://evil.invalid/g\">",
            "![x](http://evil.invalid/h.png)",
            "![x][r]\n\n[r]: http://evil.invalid/i.png",
            "<input type=image src=\"http://evil.invalid/j\"> <frame src=\"http://evil.invalid/k\"> <applet code=x>",
            "<body background=\"http://evil.invalid/l\">",
        )
        for (md in inputs) {
            val html = MarkdownHtml.render(md)!!
            assertTrue("$md -> ${tags(md)}", (tags(md) - allowed).isEmpty())
            assertFalse("$md -> $html", Regex("<[^>]*(src|background|style)\\s*=", RegexOption.IGNORE_CASE).containsMatchIn(html))
        }
    }

    fun testNoLoadKitDoesNotCreateImageViews() {
        val pane = javax.swing.JEditorPane().apply { editorKit = noLoadHtmlKit(); text = "<html><body><img src=\"http://evil.invalid/a.png\"></body></html>" }
        fun walk(v: javax.swing.text.View): List<javax.swing.text.View> = listOf(v) + (0 until v.viewCount).flatMap { walk(v.getView(it)) }
        assertTrue(walk(pane.ui.getRootView(pane)).none { it is javax.swing.text.html.ImageView })
    }

    fun testNoLoadKitBlocksAllResourceTags() {
        val pane = javax.swing.JEditorPane().apply {
            editorKit = noLoadHtmlKit()
            text = "<html><body><object data=\"http://evil.invalid/a\"></object><applet code=x></applet><input type=image src=\"http://evil.invalid/b\"></body></html>"
        }
        fun walk(v: javax.swing.text.View): List<javax.swing.text.View> = listOf(v) + (0 until v.viewCount).flatMap { walk(v.getView(it)) }
        assertTrue(walk(pane.ui.getRootView(pane)).none { it is javax.swing.text.html.ImageView || it is javax.swing.text.html.ObjectView || it is javax.swing.text.html.FormView })
    }

    fun testNoLoadKitTextFollowsPaneForeground() {
        val pane = javax.swing.JEditorPane().apply {
            editorKit = noLoadHtmlKit()
            foreground = java.awt.Color.WHITE
            text = "<html><body>plain text</body></html>"
        }
        fun walk(v: javax.swing.text.View): List<javax.swing.text.View> = listOf(v) + (0 until v.viewCount).flatMap { walk(v.getView(it)) }
        pane.setSize(200, 100)
        pane.preferredSize
        val inline = walk(pane.ui.getRootView(pane)).filterIsInstance<javax.swing.text.GlyphView>().first()
        assertEquals(java.awt.Color.WHITE, inline.foreground)
    }
}
