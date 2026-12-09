package dev.subvisor.jetbrains.approvals

import com.intellij.openapi.components.Service
import com.intellij.openapi.components.service
import com.intellij.openapi.vfs.LocalFileSystem
import com.intellij.openapi.vfs.VfsUtil
import dev.subvisor.jetbrains.rpc.SubvisorConnection
import dev.subvisor.jetbrains.toolwindow.str
import dev.subvisor.protocol.Event
import dev.subvisor.protocol.EventKind
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import java.nio.file.Path

/**
 * Refreshes a file in the VFS when an agent's edit tool (`Edit`, `MultiEdit`, `Write`, `NotebookEdit`) completes,
 * so open editors show what the agent wrote. Follows every agent's events on the main connection.
 */
@Service(Service.Level.APP)
class EditRefresher(scope: CoroutineScope) {
    init {
        scope.launch {
            val connection = service<SubvisorConnection>()
            val tracker = EditTracker()
            // Never suspends per event (liveEvents drops the oldest for a slow collector): the refresh runs on its own.
            connection.liveEvents.collect { ev ->
                if (ev.kind !in TOOL_CALL_KINDS) return@collect
                val path = tracker.onEvent(ev) { id -> connection.agents.value[id]?.cwd } ?: return@collect
                scope.launch(Dispatchers.IO) { refresh(path) }
            }
        }
    }

    private companion object {
        val TOOL_CALL_KINDS = setOf(EventKind.ToolCallRequested, EventKind.ToolCallCompleted, EventKind.ToolCallDenied)
    }

    private fun refresh(path: Path) {
        val fs = LocalFileSystem.getInstance()
        val file = fs.findFileByNioFile(path)
        if (file != null) {
            VfsUtil.markDirtyAndRefresh(true, false, false, file)
        } else {
            // A file the VFS hasn't seen yet (e.g. created by Write): refresh its directory's children.
            path.parent?.let(fs::findFileByNioFile)?.let { VfsUtil.markDirtyAndRefresh(true, false, true, it) }
        }
    }
}

/** Pairs an edit tool's `tool_call.requested` (which has the path) with its `tool_call.completed`. Not thread-safe. */
internal class EditTracker(private val max: Int = 1000) {
    private val pending = LinkedHashMap<String, Path>()

    /** The file to refresh when [ev] completes an edit tool call; null otherwise. [cwdOf] resolves relative paths. */
    fun onEvent(ev: Event, cwdOf: (String) -> String?): Path? {
        val p = ev.payload as? JsonObject ?: return null
        val key = ev.agentId + "/" + (p.str("callId") ?: return null)
        when (ev.kind) {
            EventKind.ToolCallRequested -> {
                if (p.str("tool") !in EDIT_TOOLS) return null
                val args = p["args"] as? JsonObject
                val raw = args.str("file_path") ?: args.str("notebook_path") ?: return null
                val path = resolvePath(raw, cwdOf(ev.agentId)) ?: return null
                pending[key] = path
                if (pending.size > max) pending.remove(pending.keys.first())
            }
            EventKind.ToolCallCompleted -> return pending.remove(key)
            EventKind.ToolCallDenied -> pending.remove(key)
            else -> {}
        }
        return null
    }

    private companion object {
        val EDIT_TOOLS = setOf("Edit", "MultiEdit", "Write", "NotebookEdit")
    }
}
