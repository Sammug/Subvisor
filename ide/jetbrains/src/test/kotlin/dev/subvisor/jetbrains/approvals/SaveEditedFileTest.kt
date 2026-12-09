package dev.subvisor.jetbrains.approvals

import com.intellij.openapi.command.WriteCommandAction
import com.intellij.openapi.fileEditor.FileDocumentManager
import com.intellij.openapi.vfs.LocalFileSystem
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.Approval
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import java.nio.file.Files

/**
 * Approving an edit saves the file's unsaved changes first: Claude Code edits the file on disk, and the IDE would
 * otherwise hold a modified document for a file changed underneath it.
 */
class SaveEditedFileTest : BasePlatformTestCase() {
    private fun approval(tool: String, path: String) = Approval(
        agentId = "ag_1",
        approvalId = "ap_1",
        filePath = null,
        origin = AgentOrigin.Subvisor,
        requestedAt = "2026-12-04T10:00:00Z",
        toolInput = buildJsonObject { put("file_path", path) },
        toolName = tool,
    )

    fun test_approve_edit_saves_unsaved_document() {
        val dir = Files.createTempDirectory("subvisor-save")
        try {
            val io = dir.resolve("A.kt").also { Files.writeString(it, "fun a() = 1\n") }
            val vf = LocalFileSystem.getInstance().refreshAndFindFileByNioFile(io)!!
            val fdm = FileDocumentManager.getInstance()
            val document = fdm.getDocument(vf)!!
            WriteCommandAction.runWriteCommandAction(project) { document.setText("fun a() = 2\n") }

            assertFalse("not an edit tool", saveEditedFile(approval("Bash", io.toString()), cwd = null))
            assertTrue(fdm.isDocumentUnsaved(document))

            // Relative paths resolve against the agent's cwd.
            assertTrue(saveEditedFile(approval("Edit", "A.kt"), cwd = dir.toString()))
            assertFalse(fdm.isDocumentUnsaved(document))
            assertEquals("fun a() = 2\n", Files.readString(io))
            assertFalse("nothing left to save", saveEditedFile(approval("Edit", io.toString()), cwd = null))
        } finally {
            dir.toFile().deleteRecursively()
        }
    }
}
