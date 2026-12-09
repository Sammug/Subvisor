package dev.subvisor.jetbrains.worktrees

import com.intellij.openapi.project.Project
import com.intellij.openapi.project.guessProjectDir
import com.intellij.openapi.roots.impl.DirectoryIndexExcludePolicy
import com.intellij.openapi.vfs.VirtualFile

/**
 * Excludes `<repo>/.subvisor/worktrees` (agents' git worktrees, `<repo>/.subvisor/worktrees/<agentId>`) from the project's
 * index: each worktree is a full copy of the repository, so indexing it would double the indexes and the search
 * results. Only that directory, so anything else under `<repo>/.subvisor` stays indexed. The repository
 * is the nearest directory with a `.git` entry at or above the project directory; outside a repository nothing is
 * excluded. Registered as `com.intellij.directoryIndexExcludePolicy` (plugin.xml).
 *
 * Reads the VFS only (no git, no project model), as the index asks for it while it is being built.
 */
class SubvisorWorktreesExcludePolicy(private val project: Project) : DirectoryIndexExcludePolicy {
    override fun getExcludeUrlsForProject(): Array<String> {
        val dir = project.guessProjectDir() ?: return emptyArray()
        return listOfNotNull(subvisorDirUrl(dir)).toTypedArray()
    }
}

/** The URL of `<repo>/.subvisor/worktrees` for the git repository holding [dir], or null outside one. */
internal fun subvisorDirUrl(dir: VirtualFile): String? =
    generateSequence(dir) { it.parent }.firstOrNull { it.isDirectory && it.findChild(".git") != null }?.let { it.url + "/.subvisor/worktrees" }
