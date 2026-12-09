package dev.subvisor.jetbrains.rpc

import com.intellij.openapi.diagnostic.logger
import dev.subvisor.protocol.DaemonInfo
import java.io.IOException
import java.nio.file.Files
import java.nio.file.NoSuchFileException
import java.nio.file.Path
import java.nio.file.Paths

/**
 * Finds the running daemon through its discovery file, `$SUBVISOR_HOME/daemon.json` (default `~/.subvisor`), the same
 * rule as `subvisor-client`'s `discovery.rs`. Blocking file I/O: never call it on the EDT.
 *
 * The environment and home directory are injected so tests never read the real ones.
 */
open class DaemonDiscovery(
    private val env: (String) -> String?,
    private val userHome: () -> String,
) {
    /** `$SUBVISOR_HOME` when set and non-empty, else `~/.subvisor`. */
    fun subvisorHome(): Path = env("SUBVISOR_HOME")?.takeIf { it.isNotEmpty() }?.let { Paths.get(it) }
        ?: Paths.get(userHome(), ".subvisor")

    /** The daemon's port, token, pid and version; `null` when the file is missing or unparsable. */
    fun read(): DaemonInfo? {
        val file = subvisorHome().resolve(FILE)
        val text = try {
            Files.readString(file)
        } catch (_: NoSuchFileException) {
            return null
        } catch (e: IOException) {
            LOG.debug("cannot read $file", e)
            return null
        }
        // Can be half-written only by a foreign writer: the daemon writes it atomically (rename).
        return try {
            SubvisorJson.json.decodeFromString(DaemonInfo.serializer(), text)
        } catch (_: IllegalArgumentException) { // SerializationException is one
            // Not the exception's message: it quotes the input, which holds the token.
            LOG.debug("unparsable $file")
            null
        }
    }

    private companion object {
        const val FILE = "daemon.json"
        val LOG = logger<DaemonDiscovery>()
    }
}

/** Discovery from the real environment. */
object Discovery : DaemonDiscovery(env = System::getenv, userHome = { System.getProperty("user.home") })

/**
 * Whether [pid] is a live daemon: alive, and its executable's file name is `subvisor` (`subvisor serve`). A stale discovery file's pid may
 * belong to an unrelated process by now; neither the launcher nor the connection treats that as a running daemon.
 */
internal fun isDaemonProcess(pid: Long): Boolean = ProcessHandle.of(pid).map(::isDaemonProcess).orElse(false)

internal fun isDaemonProcess(h: ProcessHandle): Boolean =
    h.isAlive && h.info().command().map { java.io.File(it).name.removeSuffix(".exe") == DAEMON_EXECUTABLE }.orElse(false)

/** The daemon is `subvisor serve`: the same executable as the CLI. */
private const val DAEMON_EXECUTABLE = "subvisor"
