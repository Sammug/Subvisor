package dev.subvisor.jetbrains.dispatch

import com.intellij.openapi.project.Project
import com.intellij.openapi.project.guessProjectDir
import com.intellij.openapi.vfs.VirtualFile
import git4idea.repo.GitRepository
import git4idea.repo.GitRepositoryManager

/** [SubvisorGitInfo] from Git4Idea's repositories (registered in `subvisor-git.xml`, so only loaded with Git4Idea). */
class GitBranch : SubvisorGitInfo {
    override fun branch(project: Project, file: VirtualFile?): String? {
        val repo = file?.let { repository(project, it) } ?: projectRepository(project)
        return repo?.currentBranchName
    }

    override fun repoRoot(project: Project): String? = projectRepository(project)?.root?.path

    /** The repository holding the project's base directory: the one `task.dispatch` (cwd = base path) works in. */
    private fun projectRepository(project: Project): GitRepository? =
        project.guessProjectDir()?.let { repository(project, it) }

    private fun repository(project: Project, file: VirtualFile): GitRepository? =
        GitRepositoryManager.getInstance(project).getRepositoryForFileQuick(file)
}
