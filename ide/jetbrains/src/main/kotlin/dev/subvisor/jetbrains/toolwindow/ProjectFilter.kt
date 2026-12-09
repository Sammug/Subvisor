package dev.subvisor.jetbrains.toolwindow

import com.intellij.openapi.application.ModalityState
import com.intellij.openapi.application.asContextElement
import com.intellij.openapi.components.service
import com.intellij.openapi.project.Project
import dev.subvisor.jetbrains.dispatch.SubvisorGitInfo
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlin.time.Duration.Companion.seconds

/**
 * A UI scope under the project's: background by default (UI work switches to the EDT), non-modal (the output view
 * writes its document there). Cancelling it leaves the project's scope alone.
 */
internal fun uiScope(project: Project): CoroutineScope = project.service<SubvisorProjectScope>().cs.let { parent ->
    CoroutineScope(
        parent.coroutineContext + SupervisorJob(parent.coroutineContext.job) + Dispatchers.Default +
            ModalityState.nonModal().asContextElement(),
    )
}

/** What decides whether an agent belongs to the project ([inThisProject]), resolved off the EDT. */
internal class ProjectFilter(project: Project, scope: CoroutineScope) {
    /** The project's base path as opened and, once resolved off the EDT, its canonical form (symlinks resolved). */
    val bases = MutableStateFlow(listOfNotNull(project.basePath?.let { path(it)?.toString() }))

    /** The project's git repository root (and its canonical form), resolved off the EDT; empty until Git knows it. */
    val repoRoots = MutableStateFlow<List<String>>(emptyList())

    init {
        scope.launch(Dispatchers.IO) {
            val real = project.basePath?.let(::realPath) ?: return@launch
            bases.value = (bases.value + real).distinct()
        }
        scope.launch(Dispatchers.IO) {
            // Git4Idea finds the repositories after the project opens: look again until it has, then now and then.
            while (!project.isDisposed) {
                val root = SubvisorGitInfo.repoRoot(project)
                repoRoots.value = listOfNotNull(root, root?.let(::realPath)).distinct()
                delay(if (root == null) REPO_RETRY else REPO_REFRESH)
            }
        }
    }

    private companion object {
        val REPO_RETRY = 5.seconds
        val REPO_REFRESH = 60.seconds
    }
}
