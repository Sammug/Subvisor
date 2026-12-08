package dev.helm.jetbrains.rpc

import dev.helm.protocol.DaemonInfo
import dev.helm.protocol.DispatchParams
import dev.helm.protocol.DispatchResult
import dev.helm.protocol.HelloParams
import dev.helm.protocol.HelloResult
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
 * The real `helmd --enable-fake` (built with `cargo build -p helmd -p helm`) on a temporary `HELM_HOME`, plus
 * the `helm` CLI for hooks. Call [close] from `@After`.
 */
class TestDaemon(private val tmp: TemporaryFolder) {
    private val repoRoot = File(System.getProperty("helm.protocolDir")).parentFile
    private val helmd = File(repoRoot, "daemon/target/debug/helmd")
    val helm = File(repoRoot, "daemon/target/debug/helm")

    /** Passed as `--claude-bin` so the daemon never probes a real `claude` install. */
    private val fakeClaude = File(repoRoot, "daemon/crates/helm-adapters/tests/fixtures/claude_code/fake-claude.sh")

    val home: File
    val discovery: DaemonDiscovery
    private var daemon: Process? = null
    private val children = mutableListOf<Process>()

    init {
        for (bin in listOf(helmd, helm)) {
            assertTrue("$bin is missing; build it first: cd daemon && cargo build -p helmd -p helm", bin.canExecute())
        }
        home = tmp.newFolder("helm-home")
        discovery = DaemonDiscovery(env = { if (it == "HELM_HOME") home.path else null }, userHome = { tmp.root.path })
    }

    fun start(): DaemonInfo {
        val p = ProcessBuilder(helmd.path, "--enable-fake", "--claude-bin", fakeClaude.path)
            .apply { environment()["HELM_HOME"] = home.path }
            .redirectErrorStream(true)
            .redirectOutput(ProcessBuilder.Redirect.appendTo(File(tmp.root, "helmd.log")))
            .start()
        daemon = p
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10)
        while (System.nanoTime() < deadline) {
            discovery.read()?.takeIf { it.pid == p.pid() }?.let { return it }
            assertTrue("helmd exited: ${File(tmp.root, "helmd.log").readText()}", p.isAlive)
            Thread.sleep(50)
        }
        throw AssertionError("helmd did not write ${discovery.helmHome()}/daemon.json")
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
     * Runs `helm hook PermissionRequest --template 2` (as the current hooks template does) for [agentId] with [toolName]/[toolInputJson], as Claude Code would. The hook
     * waits for an answer and prints the decision JSON on stdout.
     */
    fun permissionRequest(agentId: String, toolName: String, toolInputJson: String): Process {
        val hook = ProcessBuilder(helm.path, "hook", "PermissionRequest", "--template", "2")
            .apply {
                environment()["HELM_HOME"] = home.path
                environment()["HELM_AGENT_ID"] = agentId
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
        suspend fun connected(conn: HelmConnection, pid: Long, within: Duration = 10.seconds): ConnState.Connected =
            withTimeout(within) {
                conn.state.first { it is ConnState.Connected && it.info.pid == pid } as ConnState.Connected
            }
    }
}
