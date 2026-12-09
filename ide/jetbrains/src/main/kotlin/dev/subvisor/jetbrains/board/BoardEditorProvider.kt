package dev.subvisor.jetbrains.board

import com.intellij.openapi.fileEditor.FileEditor
import com.intellij.openapi.fileEditor.FileEditorLocation
import com.intellij.openapi.fileEditor.FileEditorPolicy
import com.intellij.openapi.fileEditor.FileEditorProvider
import com.intellij.openapi.fileEditor.FileEditorState
import com.intellij.openapi.project.DumbAware
import com.intellij.openapi.project.Project
import com.intellij.openapi.util.Disposer
import com.intellij.openapi.util.UserDataHolderBase
import com.intellij.openapi.vfs.VirtualFile
import java.beans.PropertyChangeListener
import javax.swing.JComponent

/** Opens [BoardFile] as the board. Nothing else. */
class BoardEditorProvider : FileEditorProvider, DumbAware {
    override fun accept(project: Project, file: VirtualFile): Boolean = file is BoardFile

    override fun createEditor(project: Project, file: VirtualFile): FileEditor = BoardEditor(project, file as BoardFile)

    override fun getEditorTypeId(): String = "subvisor-board"

    override fun getPolicy(): FileEditorPolicy = FileEditorPolicy.HIDE_DEFAULT_EDITOR
}

/** The board tab. Its collectors run until the tab closes ([dispose]). */
internal class BoardEditor(project: Project, private val boardFile: BoardFile) : UserDataHolderBase(), FileEditor {
    private val panel = BoardPanel(project, dev.subvisor.jetbrains.toolwindow.uiScope(project)).also {
        Disposer.register(this, it)
        it.start()
    }

    override fun getComponent(): JComponent = panel.component

    override fun getPreferredFocusedComponent(): JComponent = panel.component

    override fun getName(): String = BoardFile.NAME

    override fun getFile(): VirtualFile = boardFile

    override fun setState(state: FileEditorState) {}

    override fun isModified(): Boolean = false

    override fun isValid(): Boolean = true

    override fun addPropertyChangeListener(listener: PropertyChangeListener) {}

    override fun removePropertyChangeListener(listener: PropertyChangeListener) {}

    override fun getCurrentLocation(): FileEditorLocation? = null

    override fun dispose() {}
}
