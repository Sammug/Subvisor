package dev.subvisor.jetbrains.daemon

import com.intellij.openapi.components.service
import com.intellij.openapi.project.Project
import com.intellij.openapi.startup.ProjectActivity
import dev.subvisor.jetbrains.settings.SubvisorSettings
import dev.subvisor.jetbrains.ui.notifyStartFailed

/** With "start automatically" on, starts the daemon when a project opens and none is running; else nothing. */
class SubvisorStartupActivity : ProjectActivity {
    override suspend fun execute(project: Project) {
        if (!SubvisorSettings.getInstance().autoStart) return
        // start() is a no-op when a daemon is already running.
        service<DaemonLauncher>().start().exceptionOrNull()?.let { notifyStartFailed(project, it.message ?: it.toString()) }
    }
}
