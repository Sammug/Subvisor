package dev.subvisor.jetbrains.toolwindow

import dev.subvisor.jetbrains.SubvisorBundle
import dev.subvisor.protocol.Event
import dev.subvisor.protocol.EventKind
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull

/** One rendered line of an agent's output. */
sealed interface OutputLine {
    /** Assistant text: consecutive `message.delta`s joined. May span several physical lines. */
    data class Text(val text: String) : OutputLine

    /** A tool call, updated in place when it completes or is denied. */
    data class Tool(val name: String, val summary: String, val status: ToolStatus, val callId: String = "") : OutputLine

    /** A message from the developer: the task prompt (`message.user`) or a message sent while running (`message.injected`). */
    data class User(val text: String) : OutputLine

    /** State changes, session start/end, approvals, errors. */
    data class Notice(val text: String) : OutputLine
}

enum class ToolStatus { Running, Ok, Failed, Denied }

/**
 * An agent's output as lines, folded from its events. Keeps at most [maxLines] lines: beyond that the oldest are
 * dropped and [lines] starts with the one [HIDDEN] marker.
 *
 * Not thread-safe: confine it to one thread or guard it.
 */
class OutputModel(
    private val maxLines: Int = 5000,
    /** The description of the subagent with this agent id, for the label of a handed-back result. */
    private val descriptionOf: (String) -> String? = { null },
) {
    init {
        require(maxLines >= 2) { "maxLines must leave room for the hidden marker" }
    }

    private val kept = ArrayDeque<OutputLine>()

    /** Absolute index (counting dropped lines) of each tool call's line still kept. */
    private val toolIndex = HashMap<String, Long>()

    /** Approval origin by id, from `approval.requested`, for the `approval.resolved` label. */
    private val approvalTerminal = HashMap<String, Boolean>()

    /** Lines dropped from the start so far. */
    var dropped: Long = 0
        private set

    /** The lines to show, oldest first; starts with [HIDDEN] once anything was dropped. A copy. */
    val lines: List<OutputLine>
        get() = if (dropped > 0) listOf(HIDDEN) + kept else kept.toList()

    fun apply(e: Event) {
        val p = e.payload as? JsonObject
        when (e.kind) {
            EventKind.MessageDelta -> {
                val text = p.str("text") ?: return
                val last = kept.lastOrNull()
                if (last is OutputLine.Text) kept[kept.lastIndex] = OutputLine.Text(last.text + text) else add(OutputLine.Text(text))
            }
            EventKind.ToolCallRequested -> {
                val id = p.str("callId") ?: return
                add(OutputLine.Tool(p.str("tool").orEmpty(), summarizeArgs(p?.get("args")), ToolStatus.Running, id))
                toolIndex[id] = dropped + kept.size - 1
            }
            EventKind.ToolCallCompleted -> settleTool(p, if (p?.get("ok").bool() == false) ToolStatus.Failed else ToolStatus.Ok)
            EventKind.ToolCallDenied -> settleTool(p, ToolStatus.Denied)
            EventKind.MessageUser, EventKind.MessageInjected -> {
                // A background subagent's result handed back to the session: not something the developer typed.
                val handback = p.str("handback")
                if (handback != null) add(notice(msg("output.handback", descriptionOf(handback)?.takeIf { it.isNotBlank() } ?: handback)))
                else p.str("text")?.let { add(OutputLine.User(it)) }
            }
            EventKind.State -> {
                val state = p.str("state") ?: return
                val reason = p.str("reason")
                add(notice(if (reason.isNullOrBlank()) msg("output.state", state) else msg("output.state.reason", state, reason)))
            }
            EventKind.SessionStarted -> add(notice(msg("output.session.started")))
            EventKind.SessionEnded -> {
                val by = p.str("takenOverBy")
                val reason = p.str("reason")
                add(notice(when {
                    by != null -> msg("output.session.takenOver", by)
                    reason.isNullOrBlank() -> msg("output.session.ended")
                    else -> msg("output.session.ended.reason", reason)
                }))
            }
            EventKind.ApprovalRequested -> {
                val id = p.str("approvalId")
                if (id != null) approvalTerminal[id] = p.str("origin")?.let { it == "terminal" } ?: isTerminalId(e.agentId)
                val what = listOfNotNull(p.str("toolName"), p.str("filePath")).joinToString(" ")
                add(notice(msg("output.approval.requested", what)))
            }
            EventKind.ApprovalResolved -> {
                val id = p.str("approvalId")
                val terminal = id?.let { approvalTerminal.remove(it) } ?: isTerminalId(e.agentId)
                add(notice(msg("output.approval.resolved", resolvedLabel(p.str("by").orEmpty(), p.str("decision").orEmpty(), terminal))))
            }
            EventKind.Error -> add(notice(msg("output.error", p.str("message").orEmpty())))
            EventKind.TurnCompleted -> if (p?.get("ok").bool() == false) add(notice(msg("output.turn.failed", p.str("subtype").orEmpty())))
            // Reasoning, usage, file_edit.proposed, tool_call.approved: nothing to show.
            else -> {}
        }
    }

    private fun settleTool(p: JsonObject?, status: ToolStatus) {
        val id = p.str("callId") ?: return
        val abs = toolIndex.remove(id)
        if (abs != null) {
            val i = (abs - dropped).toInt()
            val line = kept[i] as OutputLine.Tool
            kept[i] = line.copy(status = status)
        } else if (!droppedCalls.remove(id)) {
            // Settled without a request we saw (e.g. an older daemon's events): show it on its own.
            add(OutputLine.Tool(p.str("tool").orEmpty(), summarizeArgs(p?.get("args")), status, id))
        }
    }

    /**
     * Calls whose line was dropped and that may still settle. Bounded: only calls dropped while running are kept,
     * and at most [maxLines] of them.
     */
    private val droppedCalls = LinkedHashSet<String>()

    private fun add(line: OutputLine) {
        kept.addLast(line)
        // Once anything is dropped, the marker takes one of the maxLines.
        if (kept.size > (if (dropped > 0) maxLines - 1 else maxLines)) {
            while (kept.size > maxLines - 1) {
                val gone = kept.removeFirst()
                dropped++
                if (gone is OutputLine.Tool && toolIndex.remove(gone.callId) != null) {
                    droppedCalls += gone.callId
                    if (droppedCalls.size > maxLines) droppedCalls.remove(droppedCalls.first())
                }
            }
        }
    }

    companion object {
        /** The first line once older lines were dropped. */
        val HIDDEN = OutputLine.Notice(SubvisorBundle.message("output.hidden"))

        private fun notice(text: String) = OutputLine.Notice(text)

        private fun msg(key: String, vararg params: Any) = SubvisorBundle.message(key, *params)

        private fun isTerminalId(agentId: String) = agentId.startsWith("term_")
    }
}

/** The `approval.resolved` label (docs/protocol-notes.md, "Labels for approval.resolved"). */
internal fun resolvedLabel(by: String, decision: String, terminal: Boolean): String = SubvisorBundle.message(
    when (by) {
        "client" -> when (decision) {
            "allow" -> "approval.label.approved"
            "deny" -> "approval.label.denied"
            else -> "approval.label.answered"
        }
        "answeredInTerminal" -> "approval.label.answeredInTerminal"
        "hookDisconnected" -> if (terminal) "approval.label.answeredInTerminal" else "approval.label.timedOut"
        "timedOut" -> if (terminal) "approval.label.timedOutTerminal" else "approval.label.notAsked"
        "agentStopped" -> "approval.label.agentStopped"
        else -> "approval.label.answered"
    },
)

private const val SUMMARY_MAX = 200
private val SUMMARY_KEYS = listOf("file_path", "path", "notebook_path", "command", "pattern", "url", "query", "description", "prompt")

/** One line describing a tool call's input: its path, command, pattern…, else its compact JSON. */
internal fun summarizeArgs(args: JsonElement?): String {
    val obj = args as? JsonObject
    val raw = when {
        args == null -> ""
        obj != null -> SUMMARY_KEYS.firstNotNullOfOrNull { obj.str(it) } ?: if (obj.isEmpty()) "" else obj.toString()
        else -> args.toString()
    }
    val oneLine = raw.replace(Regex("\\s+"), " ").trim()
    return if (oneLine.length > SUMMARY_MAX) oneLine.take(SUMMARY_MAX - 1) + "…" else oneLine
}

/** A string field, or null when absent or not a string. */
internal fun JsonObject?.str(key: String): String? = (this?.get(key) as? JsonPrimitive)?.takeIf { it.isString }?.contentOrNull

private fun JsonElement?.bool(): Boolean? = (this as? JsonPrimitive)?.booleanOrNull
