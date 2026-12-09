package dev.subvisor.jetbrains.hooks

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds

class HooksManagerTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    /** A fake `subvisor`; [body] is the shell script. */
    private fun fakeSubvisor(body: String): File {
        val dir = tmp.newFolder()
        return File(dir, "subvisor").apply { writeText("#!/bin/sh\n$body\n"); setExecutable(true) }
    }

    private fun manager(subvisor: String, onPath: File? = null, timeout: Duration = 20.seconds) =
        HooksManager(scope, subvisorSetting = { subvisor }, findOnPath = { onPath }, timeout = timeout)

    /** A fake `subvisor` that logs each call's subcommand to [log] and reports installed hooks. */
    private fun countingSubvisor(log: File): File = fakeSubvisor(
        """echo "${'$'}2" >> '${log.path}'; [ "${'$'}2" = status ] && echo '{"subvisorPathOk":true,"installed":true}'; exit 0""",
    )

    /** `subvisor hooks status` runs `claude plugin list`: a menu opening now and then doesn't run it more than every 5 min. */
    @Test
    fun menu_refresh_runs_subvisor_at_most_once_per_max_age() = runBlocking {
        val log = File(tmp.root, "calls.log")
        val m = manager(countingSubvisor(log).path)
        repeat(4) {
            m.refreshIfStale() // the menu's update()
            delay(1100)
        }
        assertEquals(listOf("status"), log.readLines())
        assertTrue(m.cached.value!!.installed)
        m.refreshIfStale(Duration.ZERO) // e.g. the tool window shown, with a shorter max age
        withTimeout(5.seconds) { while (log.readLines().size < 2) delay(50) }
    }

    /** Install refreshes the status itself; a menu opening right after doesn't run `subvisor` again. */
    @Test
    fun install_counts_as_a_refresh() = runBlocking {
        val log = File(tmp.root, "calls.log")
        val m = manager(countingSubvisor(log).path)
        assertTrue(m.install().isSuccess)
        m.refreshIfStale()
        delay(500)
        assertEquals(listOf("install", "status"), log.readLines())
    }

    @Test
    fun parses_status_json() = runBlocking {
        val subvisor = fakeSubvisor("""[ "${'$'}1 ${'$'}2 ${'$'}3" = "hooks status --json" ] && echo '{"blockedByPolicy":"disableAllHooks","subvisorPathOk":false,"installed":true}' || exit 2""")
        val s = manager(subvisor.path).status()
        assertEquals(HooksStatus(installed = true, subvisorPathOk = false, blockedByPolicy = "disableAllHooks"), s)
    }

    @Test
    fun parses_status_json_with_null_policy() = runBlocking {
        val subvisor = fakeSubvisor("""echo '{"blockedByPolicy":null,"subvisorPathOk":true,"installed":false}'""")
        val m = manager(subvisor.path)
        assertEquals(HooksStatus(installed = false, subvisorPathOk = true, blockedByPolicy = null), m.status())
        assertEquals(m.status(), m.cached.value)
    }

    @Test
    fun status_is_null_when_subvisor_missing_or_output_garbled() = runBlocking {
        assertNull(manager("", onPath = null).status())
        assertNull(manager(fakeSubvisor("echo not json").path).status())
        assertNull(manager(fakeSubvisor("exit 1").path).status())
    }

    @Test
    fun subvisor_resolved_from_path_when_not_configured() = runBlocking {
        val bin = fakeSubvisor("""echo '{"subvisorPathOk":true,"installed":true}'""")
        assertEquals(true, manager("", onPath = bin).status()?.installed)
    }

    @Test
    fun install_success_returns_stdout() = runBlocking {
        val subvisor = fakeSubvisor("echo 'Subvisor hooks installed.'")
        assertEquals("Subvisor hooks installed.", manager(subvisor.path).install().getOrThrow())
    }

    @Test
    fun install_failure_returns_manual_commands() = runBlocking {
        val subvisor = fakeSubvisor(
            "echo 'error: claude not found' >&2\n" +
                "echo 'Run these commands yourself to finish the install:' >&2\n" +
                "echo 'claude plugin marketplace add /h/claude-plugin' >&2\n" +
                "echo 'claude plugin install subvisor@subvisor-local' >&2\nexit 1",
        )
        val r = manager(subvisor.path).install()
        assertTrue(r.isFailure)
        val msg = r.exceptionOrNull()!!.message!!
        assertTrue(msg, "claude plugin marketplace add /h/claude-plugin" in msg)
        assertEquals(
            "claude plugin marketplace add /h/claude-plugin\nclaude plugin install subvisor@subvisor-local",
            manualCommands(msg),
        )
    }

    @Test
    fun install_without_subvisor_fails_clearly() = runBlocking {
        val r = manager("", onPath = null).install()
        assertTrue(r.isFailure)
        assertFalse(r.exceptionOrNull()!!.message.isNullOrBlank())
    }

    @Test
    fun uninstall_runs_the_subcommand() = runBlocking {
        val subvisor = fakeSubvisor("""[ "${'$'}2" = uninstall ] && echo gone || exit 1""")
        assertEquals("gone", manager(subvisor.path).uninstall().getOrThrow())
    }

    @Test
    fun timeout_is_a_failure() = runBlocking {
        val subvisor = fakeSubvisor("sleep 30")
        val r = manager(subvisor.path, timeout = 1.seconds).install()
        assertTrue(r.isFailure)
    }

    @Test
    fun hint_only_when_known_not_installed_and_not_blocked() {
        assertFalse(showTerminalHint(null))
        assertTrue(showTerminalHint(HooksStatus(installed = false, subvisorPathOk = true, blockedByPolicy = null)))
        assertFalse(showTerminalHint(HooksStatus(installed = true, subvisorPathOk = true, blockedByPolicy = null)))
        assertFalse(showTerminalHint(HooksStatus(installed = false, subvisorPathOk = true, blockedByPolicy = "x")))
    }
}
