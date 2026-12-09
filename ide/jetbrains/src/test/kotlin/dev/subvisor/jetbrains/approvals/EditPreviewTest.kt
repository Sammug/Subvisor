package dev.subvisor.jetbrains.approvals

import dev.subvisor.jetbrains.approvals.PreviewResult.Diff
import dev.subvisor.jetbrains.approvals.PreviewResult.Raw
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.Approval
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.addJsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class EditPreviewTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private fun edit(old: String, new: String, replaceAll: Boolean? = null, path: String = "/repo/A.kt") = buildJsonObject {
        put("file_path", path)
        put("old_string", old)
        put("new_string", new)
        if (replaceAll != null) put("replace_all", replaceAll)
    }

    @Test
    fun edit_preview_replaces_first() {
        // The only occurrence is replaced.
        assertEquals(Diff("x-a-y", "x-b-y", "/repo/A.kt"), EditPreview.proposed("Edit", edit("a", "b"), "x-a-y"))
        // replace_all: false is the same as absent.
        assertEquals(Diff("x-a-y", "x-b-y", "/repo/A.kt"), EditPreview.proposed("Edit", edit("a", "b", false), "x-a-y"))
    }

    @Test
    fun edit_preview_old_string_not_unique() {
        // Claude Code rejects a non-unique old_string without replace_all: no diff it would refuse to apply.
        val notUnique = Raw("could not preview: the text to replace appears more than once")
        assertEquals(notUnique, EditPreview.proposed("Edit", edit("a", "b"), "a-a-a"))
        assertEquals(notUnique, EditPreview.proposed("Edit", edit("a", "b", false), "a-a"))
        assertEquals(notUnique, EditPreview.proposed("MultiEdit", multiEdit("x" to "y", "a" to "b"), "x a a"))
        // A unique match next to a longer similar text is fine.
        assertEquals(Diff("ab abc", "X abc", "/repo/A.kt"), EditPreview.proposed("Edit", edit("ab ", "X "), "ab abc"))
    }

    @Test
    fun crlf_current_is_normalised() {
        // old_string comes with \n line breaks; the file on disk may have \r\n.
        val r = EditPreview.proposed("Edit", edit("a\nb", "a\nc"), "a\r\nb\r\n")
        assertEquals(Diff("a\nb\n", "a\nc\n", "/repo/A.kt"), r)
        // old_string / new_string with \r\n too.
        assertEquals(Diff("a\nb\n", "a\nc\n", "/repo/A.kt"), EditPreview.proposed("Edit", edit("a\r\nb", "a\r\nc"), "a\r\nb\r\n"))
    }

    @Test
    fun edit_preview_replace_all() {
        val r = EditPreview.proposed("Edit", edit("a", "b", replaceAll = true), "a-a-a")
        assertEquals(Diff("a-a-a", "b-b-b", "/repo/A.kt"), r)
        // Literal text, not a regex.
        assertEquals(Diff("x.y x.y", "z z", "/repo/A.kt"), EditPreview.proposed("Edit", edit("x.y", "z", true), "x.y x.y"))
    }

    @Test
    fun edit_preview_old_string_missing() {
        // The developer edited the file meanwhile: no wrong diff, no exception.
        val r = EditPreview.proposed("Edit", edit("fun old()", "fun new()"), "fun renamedMeanwhile()")
        assertEquals(Raw("could not preview: text to replace not found"), r)
        // The file is gone.
        assertEquals(Raw("could not preview: text to replace not found"), EditPreview.proposed("Edit", edit("a", "b"), null))
        // Creating a file with an empty old_string (Claude Code's Edit allows it).
        assertEquals(Diff("", "new file", "/repo/A.kt"), EditPreview.proposed("Edit", edit("", "new file"), null))
        // Malformed input: shown raw.
        assertEquals(Raw(""), EditPreview.proposed("Edit", buildJsonObject { put("file_path", "/repo/A.kt") }, "x"))
    }

    @Test
    fun multiedit_applies_in_order() {
        val input = multiEdit("a" to "b", "b-" to "c-")
        // First edit: "a-x" → "b-x"; second edit sees its result: "b-x" → "c-x".
        assertEquals(Diff("a-x", "c-x", "/repo/A.kt"), EditPreview.proposed("MultiEdit", input, "a-x"))

        val broken = multiEdit("a" to "b", "missing" to "c")
        assertEquals(Raw("could not preview: text to replace not found"), EditPreview.proposed("MultiEdit", broken, "a-x"))
    }

    @Test
    fun write_against_missing_file() {
        val input = buildJsonObject {
            put("file_path", "/repo/New.kt")
            put("content", "class New\n")
        }
        assertEquals(Diff("", "class New\n", "/repo/New.kt"), EditPreview.proposed("Write", input, null))
        assertEquals(Diff("old\n", "class New\n", "/repo/New.kt"), EditPreview.proposed("Write", input, "old\n"))
    }

    @Test
    fun other_tools_are_raw() {
        val bash = buildJsonObject { put("command", "ls") }
        assertEquals(Raw(""), EditPreview.proposed("Bash", bash, null))
        assertEquals(Raw(""), EditPreview.proposed("NotebookEdit", buildJsonObject { put("notebook_path", "/a.ipynb") }, "{}"))
    }

    @Test
    fun preview_reads_current_from_disk() {
        val file = tmp.newFile("A.kt").apply { writeText("val a = 1\n") }
        val approval = approval("Edit", edit("1", "2", path = file.path))
        assertEquals(Diff("val a = 1\n", "val a = 2\n", file.path), loadPreview(approval, cwd = null))

        // A relative path is resolved against the agent's cwd.
        val relative = approval("Edit", edit("1", "2", path = "A.kt"))
        assertEquals(Diff("val a = 1\n", "val a = 2\n", file.path), loadPreview(relative, cwd = tmp.root.path))

        // Not text: no preview.
        val bin = tmp.newFile("b.bin").apply { writeBytes(byteArrayOf(0xC3.toByte(), 0x28)) }
        val r = loadPreview(approval("Write", buildJsonObject { put("file_path", bin.path); put("content", "x") }), cwd = null)
        assertEquals(Raw("could not preview: cannot read the file"), r)
    }

    private fun multiEdit(vararg edits: Pair<String, String>) = buildJsonObject {
        put("file_path", "/repo/A.kt")
        putJsonArray("edits") {
            for ((old, new) in edits) addJsonObject {
                put("old_string", old)
                put("new_string", new)
            }
        }
    }

    private fun approval(tool: String, input: JsonObject) = Approval(
        agentId = "ag_1",
        approvalId = "ap_1",
        filePath = null,
        origin = AgentOrigin.Subvisor,
        requestedAt = "2026-12-04T10:00:00Z",
        toolInput = input,
        toolName = tool,
    )
}
