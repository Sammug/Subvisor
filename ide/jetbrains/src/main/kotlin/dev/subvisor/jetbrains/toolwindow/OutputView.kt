package dev.subvisor.jetbrains.toolwindow

import com.intellij.execution.ui.ConsoleViewContentType
import com.intellij.openapi.Disposable
import com.intellij.openapi.application.ApplicationManager
import com.intellij.openapi.command.CommandProcessor
import com.intellij.openapi.command.undo.UndoUtil
import com.intellij.openapi.editor.DefaultLanguageHighlighterColors
import com.intellij.openapi.editor.EditorFactory
import com.intellij.openapi.editor.colors.TextAttributesKey
import com.intellij.openapi.editor.ex.EditorEx
import com.intellij.openapi.editor.ex.util.EditorUtil
import com.intellij.openapi.editor.markup.HighlighterLayer
import com.intellij.openapi.editor.markup.HighlighterTargetArea
import com.intellij.openapi.editor.markup.RangeHighlighter
import com.intellij.openapi.util.text.StringUtil
import com.intellij.util.ui.JBUI
import dev.subvisor.jetbrains.SubvisorBundle
import javax.swing.JComponent

/**
 * A read-only, soft-wrapped editor showing an [OutputModel]'s lines. [show] updates the document incrementally:
 * lines are compared by identity (the model replaces a line when it changes and only appends or drops from the
 * start), so a streaming delta re-renders one line, not the whole buffer.
 *
 * Follows the end while [stickToEnd]: set initially and whenever the user scrolls to the bottom, cleared when the
 * user scrolls away. Only scrolls the user makes change it: visible-area changes during [show] and [clear] (ours:
 * the document change, the scroll to the end) are ignored, and that scroll is not animated, so a redraw in the
 * middle of an animation can't be mistaken for the user scrolling up. EDT only.
 */
internal class OutputView : Disposable {
    private val document = EditorFactory.getInstance().createDocument("")
    private val editor: EditorEx

    /** What the document shows, one entry per line, with each line's rendered length (including its `\n`). */
    private val shown = ArrayList<OutputLine>()
    private val lengths = ArrayList<Int>()
    private val highlighters = ArrayList<RangeHighlighter?>()
    private var shownDropped = 0L

    val component: JComponent get() = editor.component

    /** The document's text (tests). */
    internal val text: String get() = document.text

    /** The editor (tests). */
    internal val editorForTests: EditorEx get() = editor

    /** Whether new output scrolls the view to the end. */
    internal var stickToEnd = true
        private set

    /** True while we change the document or scroll: visible-area changes then aren't the user's. */
    private var updating = false

    init {
        UndoUtil.disableUndoFor(document)
        editor = EditorFactory.getInstance().createViewer(document) as EditorEx
        editor.settings.apply {
            isUseSoftWraps = true
            isLineNumbersShown = false
            isLineMarkerAreaShown = false
            isFoldingOutlineShown = false
            isIndentGuidesShown = false
            isRightMarginShown = false
            isCaretRowShown = false
            additionalLinesCount = 0
            additionalColumnsCount = 0
        }
        editor.setBorder(JBUI.Borders.empty())
        editor.scrollingModel.addVisibleAreaListener({ e ->
            if (!updating) stickToEnd = e.newRectangle.let { it.y + it.height >= editor.contentComponent.height - editor.lineHeight }
        }, this)
    }

    /** Shows a snapshot of an [OutputModel]: its [lines] and [dropped] count. */
    fun show(lines: List<OutputLine>, dropped: Long) = ours {
        write { sync(lines, dropped) }
        if (stickToEnd) {
            val scrolling = editor.scrollingModel
            scrolling.disableAnimation()
            try {
                EditorUtil.scrollToTheEnd(editor)
            } finally {
                scrolling.enableAnimation()
            }
        }
    }

    /** Empties the view (another agent): follows the end again. */
    fun clear() = ours {
        write { removeLines(0, shown.size) }
        shownDropped = 0
        stickToEnd = true
    }

    private fun ours(block: () -> Unit) {
        updating = true
        try {
            block()
        } finally {
            updating = false
        }
    }

    /** Document changes: a write action, outside undo (the document has none). */
    private fun write(block: () -> Unit) {
        CommandProcessor.getInstance().runUndoTransparentAction {
            ApplicationManager.getApplication().runWriteAction(block)
        }
    }

    private fun sync(lines: List<OutputLine>, dropped: Long) {
        when {
            dropped < shownDropped -> removeLines(0, shown.size) // another model: start over
            dropped > shownDropped -> {
                val m = if (shown.firstOrNull() === OutputModel.HIDDEN) 1 else 0
                val gone = (dropped - shownDropped).coerceAtMost((shown.size - m).toLong()).toInt()
                removeLines(m, m + gone)
            }
        }
        shownDropped = dropped
        if (dropped > 0 && shown.firstOrNull() !== OutputModel.HIDDEN) insertLines(0, listOf(OutputModel.HIDDEN))

        var offset = 0
        for (i in 0 until minOf(shown.size, lines.size)) {
            if (shown[i] !== lines[i]) replaceLine(i, offset, lines[i])
            offset += lengths[i]
        }
        if (shown.size > lines.size) removeLines(lines.size, shown.size)
        if (lines.size > shown.size) insertLines(shown.size, lines.subList(shown.size, lines.size))
    }

    private fun offsetOf(index: Int): Int {
        var o = 0
        for (i in 0 until index) o += lengths[i]
        return o
    }

    private fun removeLines(from: Int, to: Int) {
        if (from >= to) return
        val start = offsetOf(from)
        var end = start
        for (i in from until to) {
            end += lengths[i]
            highlighters[i]?.dispose()
        }
        document.deleteString(start, end)
        shown.subList(from, to).clear()
        lengths.subList(from, to).clear()
        highlighters.subList(from, to).clear()
    }

    private fun insertLines(at: Int, lines: List<OutputLine>) {
        if (lines.isEmpty()) return
        val start = offsetOf(at)
        val texts = lines.map(::renderLine)
        document.insertString(start, texts.joinToString(""))
        var o = start
        val added = ArrayList<RangeHighlighter?>(lines.size)
        for ((line, text) in lines.zip(texts)) {
            added += highlight(line, o, text.length)
            o += text.length
        }
        shown.addAll(at, lines)
        lengths.addAll(at, texts.map { it.length })
        highlighters.addAll(at, added)
    }

    private fun replaceLine(i: Int, offset: Int, line: OutputLine) {
        val text = renderLine(line)
        highlighters[i]?.dispose()
        document.replaceString(offset, offset + lengths[i], text)
        shown[i] = line
        lengths[i] = text.length
        highlighters[i] = highlight(line, offset, text.length)
    }

    private fun highlight(line: OutputLine, offset: Int, length: Int): RangeHighlighter? {
        val key = attributes(line) ?: return null
        // Without the trailing newline.
        return editor.markupModel.addRangeHighlighter(
            key, offset, offset + length - 1, HighlighterLayer.SYNTAX, HighlighterTargetArea.EXACT_RANGE,
        )
    }

    override fun dispose() {
        EditorFactory.getInstance().releaseEditor(editor)
    }

    private companion object {
        fun attributes(line: OutputLine): TextAttributesKey? = when (line) {
            is OutputLine.Text -> null
            is OutputLine.User -> ConsoleViewContentType.USER_INPUT_KEY
            is OutputLine.Notice -> DefaultLanguageHighlighterColors.LINE_COMMENT
            is OutputLine.Tool -> when (line.status) {
                ToolStatus.Failed, ToolStatus.Denied -> ConsoleViewContentType.ERROR_OUTPUT_KEY
                else -> DefaultLanguageHighlighterColors.METADATA
            }
        }
    }
}

/** The line as shown, ending in exactly one `\n` (documents only take `\n` separators). */
internal fun renderLine(line: OutputLine): String {
    val body = when (line) {
        is OutputLine.Text -> line.text
        is OutputLine.User -> "> " + line.text
        is OutputLine.Notice -> "— " + line.text
        is OutputLine.Tool -> buildString {
            append("▸ ").append(line.name)
            if (line.summary.isNotEmpty()) append("  ").append(line.summary)
            append("  ").append(
                when (line.status) {
                    ToolStatus.Running -> "…"
                    ToolStatus.Ok -> "✓"
                    ToolStatus.Failed -> SubvisorBundle.message("output.tool.failed")
                    ToolStatus.Denied -> SubvisorBundle.message("output.tool.denied")
                },
            )
        }
    }
    return StringUtil.convertLineSeparators(body).trimEnd('\n') + "\n"
}
