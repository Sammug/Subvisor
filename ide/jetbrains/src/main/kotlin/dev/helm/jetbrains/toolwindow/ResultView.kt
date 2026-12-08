package dev.helm.jetbrains.toolwindow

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
import dev.helm.jetbrains.HelmBundle
import java.awt.BorderLayout
import java.awt.Dimension
import java.awt.FlowLayout
import java.awt.Font
import java.awt.datatransfer.StringSelection
import javax.swing.JComponent
import javax.swing.JEditorPane
import javax.swing.JPanel

/**
 * A subagent's result (`agent.result`) above its output: the text rendered as Markdown, with *Copy* and
 * *Open in Editor*. Rendering uses the platform's bundled `org.intellij.markdown` library; if it can't be loaded (an
 * IDE that doesn't expose it), the text is shown as monospace plain text. EDT only.
 */
internal class ResultView(private val project: Project? = null, private val description: () -> String = { "" }) : JPanel(BorderLayout()), Disposable {
    private var text = ""

    private val html = JEditorPane().apply {
        isEditable = false
        editorKit = HTMLEditorKitBuilder().withWordWrapViewFactory().build()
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
            add(JBLabel(HelmBundle.message("result.title")).apply { font = JBFont.label().asBold() })
            add(ActionLink(HelmBundle.message("result.copy")) { copy() })
            add(ActionLink(HelmBundle.message("result.openInEditor")) { openInEditor() })
        }
        add(header, BorderLayout.NORTH)
        add(scroll, BorderLayout.CENTER)
    }

    /** Shows [text], replacing what was shown. */
    fun show(text: String) {
        this.text = text
        val rendered = MarkdownHtml.render(text)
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

/** Markdown to an HTML fragment with the platform's `org.intellij.markdown`, or null when that can't be loaded. */
internal object MarkdownHtml {
    // Raw HTML is allowed in Markdown, and Swing's HTML kit loads images and stylesheets from the network: drop them.
    private val UNSAFE = Regex("<\\s*/?\\s*(img|link|style|script|iframe|object|embed|base|meta)\\b[^>]*>", RegexOption.IGNORE_CASE)

    fun render(markdown: String): String? = try {
        val flavour = org.intellij.markdown.flavours.gfm.GFMFlavourDescriptor()
        val tree = org.intellij.markdown.parser.MarkdownParser(flavour).buildMarkdownTreeFromString(markdown)
        org.intellij.markdown.html.HtmlGenerator(markdown, tree, flavour).generateHtml().replace(UNSAFE, "")
    } catch (_: LinkageError) {
        null
    } catch (_: RuntimeException) {
        null
    }
}

/** `<description>.md`: the description with anything outside `[A-Za-z0-9 ._-]` replaced by `_`, cut to 60 chars. */
internal fun resultFileName(description: String): String {
    val base = description.trim().replace(Regex("[^A-Za-z0-9 ._-]"), "_").take(60).trim()
    return (base.ifEmpty { "result" }) + ".md"
}

/** A read-only in-memory Markdown file holding [text], for *Open in Editor*. */
internal fun resultFile(description: String, text: String): LightVirtualFile =
    LightVirtualFile(resultFileName(description), text).apply { isWritable = false }
