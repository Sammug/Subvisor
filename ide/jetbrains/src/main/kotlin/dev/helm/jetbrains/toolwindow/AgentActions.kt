package dev.helm.jetbrains.toolwindow

import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.daemon.TERMINAL_STATES
import dev.helm.jetbrains.rpc.NotConnected
import dev.helm.jetbrains.rpc.RpcException
import dev.helm.jetbrains.rpc.RpcTimeout
import dev.helm.protocol.AgentOrigin
import dev.helm.protocol.AgentState
import dev.helm.protocol.AgentSummary
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

/** Which per-agent actions apply to an agent, and the copy and error handling around them. */
object AgentActions {
    enum class Action { Stop, EndSession, TakeOver, Done, RemoveWorktree, Send }

    fun available(s: AgentSummary): Set<Action> {
        val ended = s.state in TERMINAL_STATES
        val helm = s.origin == AgentOrigin.Helm
        val out = mutableSetOf<Action>()
        if (!ended) out += Action.Send
        if (helm) {
            if (s.state in HELM_STOPPABLE) out += Action.Stop
            if (s.state == AgentState.Idle) out += Action.Done
            if (ended && s.worktreePath != null) out += Action.RemoveWorktree
        } else if (s.hasPid) {
            if (s.state in TERMINAL_STOPPABLE) out += Action.Stop
            if (!ended) {
                out += Action.EndSession
                out += Action.TakeOver
            }
        }
        return out
    }

    /** `agent.stop` kills a Helm-run agent but only soft-stops a terminal session. */
    fun stopLabel(s: AgentSummary): String =
        HelmBundle.message(if (s.origin == AgentOrigin.Helm) "action.stop.kill" else "action.stop.soft")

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
        is NotConnected -> HelmBundle.message("error.notConnected")
        is RpcTimeout -> HelmBundle.message("error.timeout")
        is RpcException -> when (e.code) {
            AGENT_NOT_FOUND -> HelmBundle.message("error.agentNotFound")
            AGENT_NOT_RUNNING -> HelmBundle.message("error.agentNotRunning")
            NOT_SUPPORTED_FOR_ORIGIN -> HelmBundle.message("error.notSupported")
            NO_PROCESS -> HelmBundle.message("error.noProcess")
            PROCESS_DID_NOT_EXIT -> HelmBundle.message("error.processDidNotExit")
            INBOX_FULL -> HelmBundle.message("error.inboxFull")
            else -> e.message ?: e.toString()
        }
        else -> e.message ?: e.toString()
    }

    /** Quoted for a POSIX shell unless it only has characters that need none. */
    private fun shellQuote(s: String): String =
        if (s.matches(SHELL_SAFE)) s else "'" + s.replace("'", "'\\''") + "'"

    private val SHELL_SAFE = Regex("[A-Za-z0-9_./=:@%+-]+")

    private val HELM_STOPPABLE = setOf(AgentState.Running, AgentState.AwaitingApproval, AgentState.Idle)
    private val TERMINAL_STOPPABLE = setOf(AgentState.Running, AgentState.AwaitingApproval)

    // Error codes (daemon/crates/helm-protocol/src/rpc.rs, `codes`).
    const val AGENT_NOT_FOUND = -32001
    const val AGENT_NOT_RUNNING = -32002
    const val NOT_SUPPORTED_FOR_ORIGIN = -32009
    const val NO_PROCESS = -32010
    const val TAKEOVER_FAILED = -32011
    const val WORKTREE_ERROR = -32012
    const val NOT_A_REPO = -32013
    const val PROCESS_DID_NOT_EXIT = -32014
    const val INBOX_FULL = -32015
}
