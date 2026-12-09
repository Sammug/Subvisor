package dev.subvisor.jetbrains.toolwindow

import com.intellij.openapi.components.Service
import dev.subvisor.jetbrains.daemon.TERMINAL_STATES
import dev.subvisor.protocol.AgentSummary
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

/** What the developer hid ("Clear Finished") and picked (*Review*, Take over…): [hidden] and [pinned] agent ids. */
internal data class AgentOverrides(val hidden: Set<String> = emptySet(), val pinned: Set<String> = emptySet())

/**
 * The project's "Clear Finished" and pinned agents, shared by the tool window and the board: clearing in one hides in
 * both ([visibleAgents] takes them). Immutable snapshots, so any thread can read [overrides].
 */
@Service(Service.Level.PROJECT)
class AgentVisibility {
    private val state = MutableStateFlow(AgentOverrides())
    internal val overrides: StateFlow<AgentOverrides> = state.asStateFlow()

    /** Hides every agent that has finished (a session whose subagents still run stays); agents that finish later stay until the next clear. */
    internal fun clearFinished(agents: Collection<AgentSummary>) {
        val done = agents.filter { it.state in TERMINAL_STATES }.map { it.agentId }
        state.update { it.copy(hidden = it.hidden + done) }
    }

    /** Lists [agentId] whatever the project filter, and un-hides it. */
    internal fun pin(agentId: String) {
        state.update { it.copy(hidden = it.hidden - agentId, pinned = it.pinned + agentId) }
    }

    /** Forgets agents the daemon no longer lists. */
    internal fun retain(known: Set<String>) {
        state.update { o -> if (o.hidden.all { it in known } && o.pinned.all { it in known }) o else AgentOverrides(o.hidden.filter { it in known }.toSet(), o.pinned.filter { it in known }.toSet()) }
    }
}
