package dev.helm.jetbrains.settings

import com.intellij.openapi.components.PersistentStateComponent
import com.intellij.openapi.components.RoamingType
import com.intellij.openapi.components.Service
import com.intellij.openapi.components.State
import com.intellij.openapi.components.Storage
import com.intellij.openapi.components.service
import com.intellij.util.xmlb.XmlSerializerUtil

/** IDE-side preferences (`helm.xml`). The daemon's own settings go through `settings.get/set`. */
@Service(Service.Level.APP)
@State(name = "HelmSettings", storages = [Storage("helm.xml", roamingType = RoamingType.DISABLED)])
class HelmSettings : PersistentStateComponent<HelmSettings.State> {
    class State {
        /** Path of `helmd`; empty = look it up on `PATH`. */
        var helmdPath: String = ""

        /** Start the daemon when a project opens (off by default: PLAN.md §3.4). */
        var autoStart: Boolean = false

        /** Model for new agents; empty = Claude Code's default. */
        var defaultModel: String = ""

        /** Show terminal sessions from all projects, not just the open one. */
        var showAllProjects: Boolean = false
    }

    private var state = State()

    override fun getState(): State = state

    override fun loadState(state: State) {
        XmlSerializerUtil.copyBean(state, this.state)
    }

    var helmdPath: String
        get() = state.helmdPath
        set(v) { state.helmdPath = v }
    var autoStart: Boolean
        get() = state.autoStart
        set(v) { state.autoStart = v }
    var defaultModel: String
        get() = state.defaultModel
        set(v) { state.defaultModel = v }
    var showAllProjects: Boolean
        get() = state.showAllProjects
        set(v) { state.showAllProjects = v }

    companion object {
        fun getInstance(): HelmSettings = service()
    }
}
