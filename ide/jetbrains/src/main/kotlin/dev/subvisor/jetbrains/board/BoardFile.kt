package dev.subvisor.jetbrains.board

import com.intellij.openapi.components.Service
import com.intellij.openapi.components.service
import com.intellij.openapi.fileEditor.FileEditorManager
import com.intellij.openapi.fileTypes.FileTypes
import com.intellij.openapi.project.Project
import com.intellij.testFramework.LightVirtualFile

/** The board's editor tab: no file behind it. [SubvisorBoardHost] keeps one per project, so opening it again focuses the tab. */
class BoardFile : LightVirtualFile(NAME, FileTypes.UNKNOWN, "") {
    override fun isWritable(): Boolean = false

    companion object {
        const val NAME = "Subvisor Board"
    }
}

/** The project's one [BoardFile]. */
@Service(Service.Level.PROJECT)
class SubvisorBoardHost {
    val file = BoardFile()
}

/** Opens the project's board in an editor tab, or focuses it when it is open already. EDT. */
internal fun openBoard(project: Project) {
    if (project.isDisposed) return
    FileEditorManager.getInstance(project).openFile(project.service<SubvisorBoardHost>().file, true)
}
