package dev.helm.jetbrains.worktrees

import com.intellij.openapi.application.runWriteAction
import com.intellij.openapi.roots.ProjectFileIndex
import com.intellij.openapi.roots.ex.ProjectRootManagerEx
import com.intellij.openapi.roots.impl.DirectoryIndexExcludePolicy
import com.intellij.openapi.util.EmptyRunnable
import com.intellij.openapi.project.RootsChangeRescanningInfo
import com.intellij.testFramework.fixtures.BasePlatformTestCase

/** Agents' worktrees (`<repo>/.helm/worktrees`) are not indexed: they are copies of the project. */
class WorktreesExcludePolicyTest : BasePlatformTestCase() {
    fun test_helm_dir_of_the_project_repository_is_excluded() {
        val root = myFixture.tempDirFixture.findOrCreateDir(".")
        val source = myFixture.tempDirFixture.createFile("app/Main.kt", "class Main")
        val copy = myFixture.tempDirFixture.createFile(".helm/worktrees/ag_1/app/Main.kt", "class Main")
        val chart = myFixture.tempDirFixture.createFile(".helm/templates/deployment.yaml", "kind: Deployment")
        runWriteAction { root.createChildDirectory(this, ".git") }

        val policy = project.extensionArea
            .getExtensionPoint<DirectoryIndexExcludePolicy>("com.intellij.directoryIndexExcludePolicy")
            .extensionList.filterIsInstance<HelmWorktreesExcludePolicy>().single()
        // Only the worktrees: `.helm/` may be someone else's directory too (e.g. werf's charts).
        assertEquals(listOf(root.url + "/.helm/worktrees"), policy.excludeUrlsForProject.toList())

        runWriteAction {
            ProjectRootManagerEx.getInstanceEx(project).makeRootsChange(EmptyRunnable.getInstance(), RootsChangeRescanningInfo.TOTAL_RESCAN)
        }
        val index = ProjectFileIndex.getInstance(project)
        assertTrue(index.isExcluded(copy))
        assertFalse(index.isExcluded(source))
        assertFalse(index.isExcluded(chart))
    }

    fun test_nothing_excluded_outside_a_repository() {
        myFixture.tempDirFixture.createFile("app/Main.kt", "class Main")
        assertEquals(emptyList<String>(), HelmWorktreesExcludePolicy(project).excludeUrlsForProject.toList())
    }
}
