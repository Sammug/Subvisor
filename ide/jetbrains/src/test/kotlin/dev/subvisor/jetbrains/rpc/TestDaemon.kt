package dev.subvisor.jetbrains.rpc

import dev.subvisor.protocol.DaemonInfo
import dev.subvisor.protocol.DispatchParams
import dev.subvisor.protocol.DispatchResult
import dev.subvisor.protocol.HelloParams
import dev.subvisor.protocol.HelloResult
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertTrue
import org.junit.rules.TemporaryFolder
import java.io.File
import java.util.concurrent.TimeUnit
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds

/**
 * The real `subvisor serve --enable-fake` (built with `cargo build -p subvisor`) on a temporary `SUBVISOR_HOME`, plus
 * the same `subvisor` binary for hooks. Call [close] from `@After`.
 */
class TestDaemon(private val tmp: TemporaryFolder) {
    private val repoRoot = File(System.getProperty("subvisor.protocolDir")).parentFile
    val subvisor = File(repoRoot, "daemon/target/debug/subvisor")

    /** Passed as `--claude-bin` so the daemon never probes a real `claude` install. */
    private val fakeClaude = File(repoRoot, "daemon/crates/subvisor-adapters/tests/fixtures/claude_code/fake-claude.sh")

    val home: File
    val discovery: DaemonDiscovery
    private var daemon: Process? = null
    private val children = mutableListOf<Process>()

    init {
        assertTrue("$subvisor is missing; build it first: cd daemon && cargo build -p subvisor", subvisor.canExecute())
        home = tmp.newFolder("subvisor-home")
        discovery = DaemonDiscovery(env = { if (it == "SUBVISOR_HOME") home.path else null }, userHome = { tmp.root.path })
    }

    fun start(): DaemonInfo {
        val p = ProcessBuilder(subvisor.path, "serve", "--enable-fake", "--claude-bin", fakeClaude.path)
            .apply { environment()["SUBVISOR_HOME"] = home.path }
            .redirectErrorStream(true)
            .redirectOutput(ProcessBuilder.Redirect.appendTo(File(tmp.root, "daemon.log")))
            .start()
        daemon = p
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10)
        while (System.nanoTime() < deadline) {
            discovery.read()?.takeIf { it.pid == p.pid() }?.let { return it }
            assertTrue("the daemon exited: ${File(tmp.root, "daemon.log").readText()}", p.isAlive)
            Thread.sleep(50)
        }
        throw AssertionError("the daemon did not write ${discovery.subvisorHome()}/daemon.json")
    }

    fun kill() {
        daemon!!.destroyForcibly().waitFor(5, TimeUnit.SECONDS)
    }

    fun close() {
        children.forEach { it.destroyForcibly().waitFor(5, TimeUnit.SECONDS) }
        daemon?.destroyForcibly()?.waitFor(5, TimeUnit.SECONDS)
    }

    /** A connected client for the side the test plays itself: another IDE window, or the CLI. Close it. */
    suspend fun client(scope: CoroutineScope, approvals: Boolean = false): RpcClient {
        val client = RpcClient(discovery.read()!!, scope)
        client.request<HelloParams, HelloResult>("session.hello", HelloParams(approvals = approvals, client = "test", protocol = 1))
        return client
    }

    /** Dispatches a fake agent through a separate client, as another IDE window or the CLI would. */
    suspend fun dispatch(scope: CoroutineScope, cwd: File, prompt: String = "say hello"): String {
        val client = client(scope)
        try {
            return client.request<DispatchParams, DispatchResult>(
                "task.dispatch",
                DispatchParams(prompt = prompt, cwd = cwd.path, provider = "fake"),
            ).agentId
        } finally {
            client.close()
        }
    }

    /**
     * Runs `subvisor hook PermissionRequest --template 2` (as the current hooks template does) for [agentId] with [toolName]/[toolInputJson], as Claude Code would. The hook
     * waits for an answer and prints the decision JSON on stdout.
     */
    fun permissionRequest(agentId: String, toolName: String, toolInputJson: String): Process {
        val hook = ProcessBuilder(subvisor.path, "hook", "PermissionRequest", "--template", "2")
            .apply {
                environment()["SUBVISOR_HOME"] = home.path
                environment()["SUBVISOR_AGENT_ID"] = agentId
            }
            .redirectError(ProcessBuilder.Redirect.DISCARD)
            .start()
        children += hook
        hook.outputStream.use {
            it.write(
                """{"session_id":"s1","hook_event_name":"PermissionRequest","tool_name":"$toolName",
                   "tool_input":$toolInputJson,"cwd":"/tmp"}""".toByteArray(),
            )
        }
        return hook
    }

    companion object {
        suspend fun connected(conn: SubvisorConnection, pid: Long, within: Duration = 10.seconds): ConnState.Connected =
            withTimeout(within) {
                conn.state.first { it is ConnState.Connected && it.info.pid == pid } as ConnState.Connected
            }
    }
}
