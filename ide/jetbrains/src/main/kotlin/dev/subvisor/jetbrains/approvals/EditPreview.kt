package dev.subvisor.jetbrains.approvals

import dev.subvisor.jetbrains.SubvisorBundle
import dev.subvisor.jetbrains.toolwindow.str
import dev.subvisor.protocol.Approval
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import java.nio.file.Files
import java.nio.file.InvalidPathException
import java.nio.file.NoSuchFileException
import java.nio.file.Path

/** What an approval card can show for a tool call: a before/after diff, or the raw input (with why, if it should have been a diff). */
sealed interface PreviewResult {
    data class Diff(val before: String, val after: String, val path: String) : PreviewResult

    /** [reason] is empty when the tool has no preview, or starts with "could not preview" when it should have had one. */
    data class Raw(val reason: String) : PreviewResult
}

/** The file content Claude Code's edit tools would produce, applied to the current content. Pure: no I/O. */
object EditPreview {
    /** Tools [proposed] can preview. */
    val TOOLS = setOf("Edit", "MultiEdit", "Write")

    /**
     * The proposed change of [toolName] with [input] to a file whose content is [current] (null: the file doesn't exist).
     * A `\r\n` in [current] is read as `\n` (the edits' text uses `\n`; the diff viewer shows separators anyway).
     * - `Edit`: `old_string` → `new_string`, all occurrences when `replace_all`; else it must occur exactly once, as
     *   Claude Code requires.
     * - `MultiEdit`: each of `edits[]` in order, on the previous one's result; the first that fails makes it [PreviewResult.Raw].
     * - `Write`: `content` replaces the file.
     * - Anything else: `Raw("")`.
     */
    fun proposed(toolName: String, input: JsonObject, current: String?): PreviewResult {
        if (toolName !in TOOLS) return PreviewResult.Raw("")
        val path = input.str("file_path") ?: return PreviewResult.Raw("")
        val before = current?.let(::lf)
        val after = when (toolName) {
            "Write" -> input.str("content")?.let(::lf) ?: return PreviewResult.Raw("")
            "Edit" -> applyEdit(before, input).let { it as? Applied.Ok ?: return it.raw() }.text
            else -> {
                val edits = input["edits"] as? JsonArray ?: return PreviewResult.Raw("")
                var text = before
                for (e in edits) {
                    val edit = e as? JsonObject ?: return PreviewResult.Raw("")
                    text = applyEdit(text, edit).let { it as? Applied.Ok ?: return it.raw() }.text
                }
                text ?: return PreviewResult.Raw("")
            }
        }
        return PreviewResult.Diff(before ?: "", after, path)
    }

    private sealed interface Applied {
        data class Ok(val text: String) : Applied

        /** Not an edit Subvisor understands: shown raw, without a reason. */
        data object Malformed : Applied

        data class Failed(val reasonKey: String) : Applied

        fun raw(): PreviewResult.Raw = when (this) {
            is Failed -> PreviewResult.Raw(SubvisorBundle.message(reasonKey))
            else -> PreviewResult.Raw("")
        }
    }

    /** [edit] applied to [text] (null: no file). */
    private fun applyEdit(text: String?, edit: JsonObject): Applied {
        val old = edit.str("old_string")?.let(::lf) ?: return Applied.Malformed
        val new = edit.str("new_string")?.let(::lf) ?: return Applied.Malformed
        // An empty old_string creates the file (Claude Code refuses it on a file with content).
        if (old.isEmpty()) return if (text.isNullOrEmpty()) Applied.Ok(new) else Applied.Failed(NOT_FOUND)
        val first = text?.indexOf(old) ?: -1
        if (text == null || first < 0) return Applied.Failed(NOT_FOUND)
        if ((edit["replace_all"] as? JsonPrimitive)?.booleanOrNull == true) return Applied.Ok(text.replace(old, new))
        if (text.indexOf(old, first + old.length) >= 0) return Applied.Failed(NOT_UNIQUE)
        return Applied.Ok(text.replaceRange(first, first + old.length, new))
    }

    /** `\r\n` as `\n`, the same for the file and the edits' text. */
    private fun lf(s: String) = s.replace("\r\n", "\n")

    private const val NOT_FOUND = "approval.preview.notFound"
    private const val NOT_UNIQUE = "approval.preview.notUnique"
}

/** Larger files aren't previewed. */
private const val MAX_PREVIEW_BYTES = 4L * 1024 * 1024

/**
 * [approval]'s preview against the file on disk (what Claude Code edits), with a relative path resolved against the
 * agent's [cwd]. Blocking I/O: never on the EDT. Takes the input from `SubvisorConnection.approvals` (unredacted once
 * listed), never from the stored `approval.requested` event.
 */
internal fun loadPreview(approval: Approval, cwd: String?): PreviewResult {
    if (approval.toolName !in EditPreview.TOOLS) return PreviewResult.Raw("")
    val input = approval.toolInput as? JsonObject ?: return PreviewResult.Raw("")
    val raw = input.str("file_path") ?: return PreviewResult.Raw("")
    val path = resolvePath(raw, cwd) ?: return PreviewResult.Raw("")
    val current = try {
        readText(path)
    } catch (_: IOException) {
        return PreviewResult.Raw(SubvisorBundle.message("approval.preview.unreadable"))
    }
    return when (val r = EditPreview.proposed(approval.toolName, input, current)) {
        is PreviewResult.Diff -> r.copy(path = path.toString())
        is PreviewResult.Raw -> r
    }
}

/** [raw] as an absolute path: relative ones against [cwd]. Null when that isn't possible. */
internal fun resolvePath(raw: String, cwd: String?): Path? = try {
    val p = Path.of(raw)
    when {
        p.isAbsolute -> p.normalize()
        !cwd.isNullOrEmpty() -> Path.of(cwd).resolve(p).normalize()
        else -> null
    }
} catch (_: InvalidPathException) {
    null
}

/** The file's text (UTF-8); null when it doesn't exist. Throws [IOException] when it can't be read as text. */
private fun readText(path: Path): String? {
    val bytes = try {
        if (Files.size(path) > MAX_PREVIEW_BYTES) throw IOException("$path is too large to preview")
        Files.readAllBytes(path)
    } catch (_: NoSuchFileException) {
        return null
    }
    try {
        return Charsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT)
            .decode(ByteBuffer.wrap(bytes))
            .toString()
    } catch (e: CharacterCodingException) {
        throw IOException("$path is not UTF-8 text", e)
    }
}
