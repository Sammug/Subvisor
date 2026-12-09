package dev.subvisor.jetbrains.toolwindow

import dev.subvisor.jetbrains.SubvisorBundle
import dev.subvisor.jetbrains.daemon.TERMINAL_STATES
import dev.subvisor.jetbrains.rpc.NotConnected
import dev.subvisor.jetbrains.rpc.RpcException
import dev.subvisor.jetbrains.rpc.RpcTimeout
import dev.subvisor.protocol.AgentOrigin
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.AgentSummary
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

/** Which per-agent actions apply to an agent, and the copy and error handling around them. */
object AgentActions {
    enum class Action { Stop, EndSession, TakeOver, Done, RemoveWorktree, Send, Pause, Resume, ViewResult, PauseAll, ResumeAll }

    /**
     * What [s] offers. [children] are a session's subagents (for *Pause All* / *Resume All*); a subagent is controlled
     * by its own rows whatever its (inherited) origin.
     */
    fun available(s: AgentSummary, children: List<AgentSummary> = emptyList()): Set<Action> {
        if (s.isSubagent) return subagentActions(s)
        val ended = s.state in TERMINAL_STATES
        val subvisor = s.origin == AgentOrigin.Subvisor
        val out = mutableSetOf<Action>()
        if (!ended) out += Action.Send
        if (subvisor) {
            if (s.state in SUBVISOR_STOPPABLE) out += Action.Stop
            if (s.state == AgentState.Idle) out += Action.Done
            if (ended && s.worktreePath != null) out += Action.RemoveWorktree
        } else {
            // A soft stop through the hooks: no pid needed. Also for an idle session whose subagents still run: Stop
            // stops everything in it (spec G4).
            if (s.state in TERMINAL_STOPPABLE || children.any { it.state !in TERMINAL_STATES }) out += Action.Stop
            // These signal the process.
            if (s.hasPid && !ended) {
                out += Action.EndSession
                out += Action.TakeOver
            }
        }
        out += pauseAllActions(s, children)
        return out
    }

    private fun subagentActions(s: AgentSummary): Set<Action> {
        val out = mutableSetOf<Action>()
        if (s.state in SUBAGENT_RUNNING) {
            out += if (s.isPausing) Action.Resume else Action.Pause
            out += Action.Stop
        } else if (s.state == AgentState.Paused) {
            out += Action.Resume
            out += Action.Stop
        }
        if (s.hasResult) out += Action.ViewResult
        return out
    }

    /** *Resume All* when the session or any subagent is paused or pausing, else *Pause All* while something still runs. */
    private fun pauseAllActions(s: AgentSummary, children: List<AgentSummary>): Set<Action> {
        if (s.state in TERMINAL_STATES && children.none { it.state !in TERMINAL_STATES }) return emptySet()
        val held = (children + s).any { it.state == AgentState.Paused || it.isPausing }
        return when {
            held -> setOf(Action.ResumeAll)
            children.any { it.state !in TERMINAL_STATES } -> setOf(Action.PauseAll)
            else -> emptySet()
        }
    }

    /** `agent.stop` kills a Subvisor-run session; a subagent (whatever its origin) is only stopped at its next tool call. */
    fun stopKills(s: AgentSummary): Boolean = s.origin == AgentOrigin.Subvisor && !s.isSubagent

    /** `agent.stop` kills a Subvisor-run agent but only soft-stops a terminal session. */
    fun stopLabel(s: AgentSummary): String =
        SubvisorBundle.message(if (stopKills(s)) "action.stop.kill" else "action.stop.soft")

    /**
     * The *Done* label key for a Subvisor-run session: while background subagents still run, the daemon defers the finish
     * until they are done (spec §5.3), and the button says so.
     */
    fun doneLabelKey(s: AgentSummary): String =
        if (s.runningSubagentsOrZero > 0) "action.done.whenSubagentsFinish" else "action.done"

    /** `WORKTREE_ERROR` with `data.changedFiles`: the worktree is dirty, offer `force`. Null for any other error. */
    fun changedFiles(e: RpcException): List<String>? {
        if (e.code != WORKTREE_ERROR) return null
        val files = (e.data as? JsonObject)?.get("changedFiles") as? JsonArray ?: return null
        return files.mapNotNull { (it as? JsonPrimitive)?.contentOrNull }
    }

    /** `TAKEOVER_FAILED` with `data: {sessionId, cwd}`: the shell command that resumes the session in a terminal. */
    fun resumeCommand(e: RpcException): String? {
        if (e.code != TAKEOVER_FAILED) return null
        val data = e.data as? JsonObject
        val session = data.str("sessionId") ?: return null
        val cwd = data.str("cwd")
        val resume = "claude --resume ${shellQuote(session)}"
        return if (cwd.isNullOrEmpty()) resume else "cd ${shellQuote(cwd)} && $resume"
    }

    /** A short, user-facing reason for a failed call. */
    fun describe(e: Throwable): String = when (e) {
        is NotConnected -> SubvisorBundle.message("error.notConnected")
        is RpcTimeout -> SubvisorBundle.message("error.timeout")
        is RpcException -> when (e.code) {
            AGENT_NOT_FOUND -> SubvisorBundle.message("error.agentNotFound")
            AGENT_NOT_RUNNING -> SubvisorBundle.message("error.agentNotRunning")
            NOT_SUPPORTED_FOR_ORIGIN -> SubvisorBundle.message("error.notSupported")
            NO_PROCESS -> SubvisorBundle.message("error.noProcess")
            PROCESS_DID_NOT_EXIT -> SubvisorBundle.message("error.processDidNotExit")
            INBOX_FULL -> SubvisorBundle.message("error.inboxFull")
            NOT_SUPPORTED_FOR_KIND -> SubvisorBundle.message("error.notSupportedForKind")
            NO_RESULT -> SubvisorBundle.message("error.noResult")
            else -> e.message ?: e.toString()
        }
        else -> e.message ?: e.toString()
    }

    /** Quoted for a POSIX shell unless it only has characters that need none. */
    private fun shellQuote(s: String): String =
        if (s.matches(SHELL_SAFE)) s else "'" + s.replace("'", "'\\''") + "'"

    private val SHELL_SAFE = Regex("[A-Za-z0-9_./=:@%+-]+")

    private val SUBVISOR_STOPPABLE = setOf(AgentState.Running, AgentState.AwaitingApproval, AgentState.Idle)
    private val SUBAGENT_RUNNING = setOf(AgentState.Running, AgentState.AwaitingApproval)
    /** In a turn: a held (paused) main thread too, whose held call Stop denies at once. */
    private val TERMINAL_STOPPABLE = setOf(AgentState.Running, AgentState.AwaitingApproval, AgentState.Paused)

    // Error codes (daemon/crates/subvisor-protocol/src/rpc.rs, `codes`).
    const val AGENT_NOT_FOUND = -32001
    const val AGENT_NOT_RUNNING = -32002
    const val NOT_SUPPORTED_FOR_ORIGIN = -32009
    const val NO_PROCESS = -32010
    const val TAKEOVER_FAILED = -32011
    const val WORKTREE_ERROR = -32012
    const val NOT_A_REPO = -32013
    const val PROCESS_DID_NOT_EXIT = -32014
    const val INBOX_FULL = -32015
    const val NOT_SUPPORTED_FOR_KIND = -32016
    const val NO_RESULT = -32017
}
