package dev.helm.jetbrains.approvals

import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.toolwindow.str
import dev.helm.protocol.Approval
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
     * - `Edit`: `old_string` → `new_string`, all occurrences when `replace_all`, else the first.
     * - `MultiEdit`: each of `edits[]` in order, on the previous one's result; the first that fails makes it [PreviewResult.Raw].
     * - `Write`: `content` replaces the file.
     * - Anything else: `Raw("")`.
     */
    fun proposed(toolName: String, input: JsonObject, current: String?): PreviewResult {
        if (toolName !in TOOLS) return PreviewResult.Raw("")
        val path = input.str("file_path") ?: return PreviewResult.Raw("")
        val after = when (toolName) {
            "Write" -> input.str("content") ?: return PreviewResult.Raw("")
            "Edit" -> applyEdit(current, input) ?: return failed(input)
            else -> {
                val edits = input["edits"] as? JsonArray ?: return PreviewResult.Raw("")
                var text = current
                for (e in edits) {
                    val edit = e as? JsonObject ?: return PreviewResult.Raw("")
                    text = applyEdit(text, edit) ?: return failed(edit)
                }
                text ?: return PreviewResult.Raw("")
            }
        }
        return PreviewResult.Diff(current ?: "", after, path)
    }

    /** [edit] applied to [text]; null when its `old_string` isn't there (or the edit is malformed). */
    private fun applyEdit(text: String?, edit: JsonObject): String? {
        val old = edit.str("old_string") ?: return null
        val new = edit.str("new_string") ?: return null
        // An empty old_string creates the file (Claude Code refuses it on a file with content).
        if (old.isEmpty()) return if (text.isNullOrEmpty()) new else null
        if (text == null || !text.contains(old)) return null
        val all = (edit["replace_all"] as? JsonPrimitive)?.booleanOrNull == true
        return if (all) text.replace(old, new) else text.replaceFirst(old, new)
    }

    /** Malformed input is shown raw; well-formed input whose text isn't there says so. */
    private fun failed(edit: JsonObject): PreviewResult.Raw =
        if (edit.str("old_string") == null || edit.str("new_string") == null) PreviewResult.Raw("")
        else PreviewResult.Raw(HelmBundle.message("approval.preview.notFound"))
}

/** Larger files aren't previewed. */
private const val MAX_PREVIEW_BYTES = 4L * 1024 * 1024

/**
 * [approval]'s preview against the file on disk (what Claude Code edits), with a relative path resolved against the
 * agent's [cwd]. Blocking I/O: never on the EDT. Takes the input from `HelmConnection.approvals` (unredacted once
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
        return PreviewResult.Raw(HelmBundle.message("approval.preview.unreadable"))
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
