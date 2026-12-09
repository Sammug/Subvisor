package dev.subvisor.jetbrains.toolwindow

import com.intellij.openapi.Disposable
import com.intellij.openapi.fileEditor.FileEditorManager
import com.intellij.openapi.ide.CopyPasteManager
import com.intellij.openapi.project.Project
import com.intellij.testFramework.LightVirtualFile
import com.intellij.ui.components.ActionLink
import com.intellij.ui.components.JBLabel
import com.intellij.ui.components.JBScrollPane
import com.intellij.ui.components.JBTextArea
import com.intellij.util.ui.HTMLEditorKitBuilder
import com.intellij.util.ui.JBFont
import com.intellij.util.ui.JBUI
import com.intellij.util.ui.UIUtil
import dev.subvisor.jetbrains.SubvisorBundle
import java.awt.BorderLayout
import java.awt.Dimension
import java.awt.FlowLayout
import java.awt.Font
import java.awt.datatransfer.StringSelection
import javax.swing.JComponent
import javax.swing.JEditorPane
import javax.swing.JPanel
import javax.swing.text.Element
import javax.swing.text.View
import javax.swing.text.StyleConstants
import javax.swing.text.html.HTML
import javax.swing.text.html.HTMLEditorKit
import javax.swing.text.html.InlineView

/**
 * A subagent's result (`agent.result`) above its output: the text rendered as Markdown, with *Copy* and
 * *Open in Editor*. Rendering uses the platform's bundled `org.intellij.markdown` library; if it can't be loaded (an
 * IDE that doesn't expose it), the text is shown as monospace plain text. EDT only.
 */
internal class ResultView(
    private val project: Project? = null,
    private val description: () -> String = { "" },
    // A lambda, not `MarkdownHtml::render`: MarkdownHtml is loaded at the first render, not with this view.
    private val renderMarkdown: (String) -> String? = { MarkdownHtml.render(it) },
) : JPanel(BorderLayout()), Disposable {
    private var text = ""

    private val html = JEditorPane().apply {
        isEditable = false
        editorKit = noLoadHtmlKit()
        border = JBUI.Borders.empty(4, 8)
    }
    private val plain = JBTextArea().apply {
        isEditable = false
        lineWrap = true
        wrapStyleWord = true
        font = Font(Font.MONOSPACED, Font.PLAIN, JBFont.label().size)
        border = JBUI.Borders.empty(4, 8)
    }
    private val scroll = JBScrollPane(plain).apply { border = JBUI.Borders.empty() }

    /** Whether the Markdown rendering is in use (tests). */
    internal val showsHtml: Boolean get() = scroll.viewport.view === html

    init {
        val header = JPanel(FlowLayout(FlowLayout.LEFT, JBUI.scale(8), 0)).apply {
            border = JBUI.Borders.empty(4, 8, 0, 8)
            add(JBLabel(SubvisorBundle.message("result.title")).apply { font = JBFont.label().asBold() })
            add(ActionLink(SubvisorBundle.message("result.copy")) { copy() })
            add(ActionLink(SubvisorBundle.message("result.openInEditor")) { openInEditor() })
        }
        add(header, BorderLayout.NORTH)
        add(scroll, BorderLayout.CENTER)
    }

    /** Shows [text], replacing what was shown. */
    fun show(text: String) {
        this.text = text
        // Linking MarkdownHtml (verifying it loads the library's classes) throws here, outside `render`'s own catch.
        val rendered = try {
            renderMarkdown(text)
        } catch (_: LinkageError) {
            null
        }
        if (rendered != null) {
            html.text = "<html><body style=\"font-family:${UIUtil.getLabelFont().family};font-size:${UIUtil.getLabelFont().size}pt\">$rendered</body></html>"
            html.caretPosition = 0
            scroll.setViewportView(html)
        } else {
            plain.text = text
            plain.caretPosition = 0
            scroll.setViewportView(plain)
        }
    }

    fun copy() = CopyPasteManager.getInstance().setContents(StringSelection(text))

    private fun openInEditor() {
        val project = project?.takeIf { !it.isDisposed } ?: return
        FileEditorManager.getInstance(project).openFile(resultFile(description(), text), true)
    }

    /** Scrolls to and focuses the result (*View Result*). */
    fun focusResult() {
        scrollRectToVisible(java.awt.Rectangle(0, 0, width, height))
        scroll.viewport.view?.requestFocusInWindow()
    }

    override fun getPreferredSize(): Dimension {
        val p = super.getPreferredSize()
        return Dimension(p.width, minOf(p.height, JBUI.scale(MAX_HEIGHT)))
    }

    override fun getMaximumSize(): Dimension = Dimension(Int.MAX_VALUE, preferredSize.height)

    override fun dispose() {}

    private companion object {
        const val MAX_HEIGHT = 240
    }
}

/**
 * Markdown to an HTML fragment with the platform's `org.intellij.markdown`, or null when that can't be loaded.
 *
 * The result is model-produced text, so it is never trusted to produce markup: raw HTML in the Markdown (blocks and
 * inline tags) and images (`![alt](url)`) are rendered as escaped text, so the only tags in the output are the ones
 * the generator itself emits for Markdown syntax. No sanitizing of generated HTML by pattern.
 */
internal object MarkdownHtml {
    fun render(markdown: String): String? = try {
        val flavour = SafeFlavour()
        val tree = org.intellij.markdown.parser.MarkdownParser(flavour).buildMarkdownTreeFromString(markdown)
        org.intellij.markdown.html.HtmlGenerator(markdown, tree, flavour).generateHtml()
    } catch (_: LinkageError) {
        null
    } catch (_: RuntimeException) {
        null
    }

    private class SafeFlavour : org.intellij.markdown.flavours.gfm.GFMFlavourDescriptor() {
        override fun createHtmlGeneratingProviders(
            linkMap: org.intellij.markdown.parser.LinkMap,
            baseURI: java.net.URI?,
        ): Map<org.intellij.markdown.IElementType, org.intellij.markdown.html.GeneratingProvider> {
            val text = object : org.intellij.markdown.html.GeneratingProvider {
                override fun processNode(
                    visitor: org.intellij.markdown.html.HtmlGenerator.HtmlGeneratingVisitor,
                    text: String,
                    node: org.intellij.markdown.ast.ASTNode,
                ) = visitor.consumeHtml(escapeHtml(text.substring(node.startOffset, node.endOffset)))
            }
            return super.createHtmlGeneratingProviders(linkMap, baseURI) + mapOf(
                org.intellij.markdown.MarkdownElementTypes.HTML_BLOCK to text,
                org.intellij.markdown.MarkdownTokenTypes.HTML_TAG to text,
                org.intellij.markdown.MarkdownElementTypes.IMAGE to text,
            )
        }
    }

    private fun escapeHtml(s: String) = s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;").replace("\"", "&quot;")
}

/** `<description>.md`: the description with anything outside `[A-Za-z0-9 ._-]` replaced by `_`, cut to 60 chars. */
internal fun resultFileName(description: String): String {
    val base = description.trim().replace(Regex("[^A-Za-z0-9 ._-]"), "_").take(60).trim()
    return (base.ifEmpty { "result" }) + ".md"
}

/** A read-only in-memory Markdown file holding [text], for *Open in Editor*. */
internal fun resultFile(description: String, text: String): LightVirtualFile =
    LightVirtualFile(resultFileName(description), text).apply { isWritable = false }

/**
 * IntelliJ's theme-aware, word-wrapping HTML kit that never fetches anything: views for the tags that load resources
 * (images, objects, applets, frames, inputs) are plain inline views. A second layer behind [MarkdownHtml], which
 * doesn't emit those tags anyway.
 */
internal fun noLoadHtmlKit(): HTMLEditorKit = HTMLEditorKitBuilder()
    .withWordWrapViewFactory()
    .withViewFactoryExtensions({ elem: Element, view: View ->
        if (elem.attributes.getAttribute(StyleConstants.NameAttribute) in BLOCKED_TAGS) InlineView(elem) else view
    })
    .build()

private val BLOCKED_TAGS = setOf(HTML.Tag.IMG, HTML.Tag.OBJECT, HTML.Tag.APPLET, HTML.Tag.FRAME, HTML.Tag.FRAMESET, HTML.Tag.INPUT)
