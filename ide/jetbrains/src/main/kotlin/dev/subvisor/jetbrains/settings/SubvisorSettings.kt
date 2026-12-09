package dev.subvisor.jetbrains.settings

import com.intellij.openapi.components.PersistentStateComponent
import com.intellij.openapi.components.RoamingType
import com.intellij.openapi.components.Service
import com.intellij.openapi.components.State
import com.intellij.openapi.components.Storage
import com.intellij.openapi.components.service
import com.intellij.util.xmlb.XmlSerializerUtil
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** IDE-side preferences (`subvisor.xml`). The daemon's own settings go through `settings.get/set`. */
@Service(Service.Level.APP)
@State(name = "SubvisorSettings", storages = [Storage("subvisor.xml", roamingType = RoamingType.DISABLED)])
class SubvisorSettings : PersistentStateComponent<SubvisorSettings.State> {
    class State {
        /** Path of `subvisor` (the daemon is `subvisor serve`); empty = look it up on `PATH`. */
        var subvisorPath: String = ""

        /** Start the daemon when a project opens (off by default: PLAN.md §3.4). */
        var autoStart: Boolean = false

        /** Model for new agents; empty = Claude Code's default. */
        var defaultModel: String = ""

        /** List agents (Subvisor-run and terminal sessions) from all projects, not just the open one. */
        var showAllProjects: Boolean = false
    }

    private var state = State()
    private val _showAllProjects = MutableStateFlow(state.showAllProjects)

    /** [showAllProjects], for views that must follow changes as they are applied. */
    val showAllProjectsFlow: StateFlow<Boolean> = _showAllProjects.asStateFlow()

    override fun getState(): State = state

    override fun loadState(state: State) {
        XmlSerializerUtil.copyBean(state, this.state)
        _showAllProjects.value = this.state.showAllProjects
    }

    var subvisorPath: String
        get() = state.subvisorPath
        set(v) { state.subvisorPath = v }
    var autoStart: Boolean
        get() = state.autoStart
        set(v) { state.autoStart = v }
    var defaultModel: String
        get() = state.defaultModel
        set(v) { state.defaultModel = v }
    var showAllProjects: Boolean
        get() = state.showAllProjects
        set(v) {
            state.showAllProjects = v
            _showAllProjects.value = v
        }

    companion object {
        fun getInstance(): SubvisorSettings = service()
    }
}
