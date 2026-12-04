package dev.helm.jetbrains.hooks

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

    /** A fake `helm` next to a (non-existent) `helmd` setting; [body] is the shell script. */
    private fun fakeHelm(body: String): File {
        val dir = tmp.newFolder()
        File(dir, "helm").apply { writeText("#!/bin/sh\n$body\n"); setExecutable(true) }
        return File(dir, "helmd")
    }

    private fun manager(helmd: String, onPath: File? = null, timeout: Duration = 20.seconds) =
        HooksManager(scope, helmdSetting = { helmd }, findOnPath = { onPath }, timeout = timeout)

    /** A fake `helm` that logs each call's subcommand to [log] and reports installed hooks. */
    private fun countingHelm(log: File): File = fakeHelm(
        """echo "${'$'}2" >> '${log.path}'; [ "${'$'}2" = status ] && echo '{"helmPathOk":true,"installed":true}'; exit 0""",
    )

    /** `helm hooks status` runs `claude plugin list`: a menu opening now and then doesn't run it more than every 5 min. */
    @Test
    fun menu_refresh_runs_helm_at_most_once_per_max_age() = runBlocking {
        val log = File(tmp.root, "calls.log")
        val m = manager(countingHelm(log).path)
        repeat(4) {
            m.refreshIfStale() // the menu's update()
            delay(1100)
        }
        assertEquals(listOf("status"), log.readLines())
        assertTrue(m.cached.value!!.installed)
        m.refreshIfStale(Duration.ZERO) // e.g. the tool window shown, with a shorter max age
        withTimeout(5.seconds) { while (log.readLines().size < 2) delay(50) }
    }

    /** Install refreshes the status itself; a menu opening right after doesn't run `helm` again. */
    @Test
    fun install_counts_as_a_refresh() = runBlocking {
        val log = File(tmp.root, "calls.log")
        val m = manager(countingHelm(log).path)
        assertTrue(m.install().isSuccess)
        m.refreshIfStale()
        delay(500)
        assertEquals(listOf("install", "status"), log.readLines())
    }

    @Test
    fun parses_status_json() = runBlocking {
        val helmd = fakeHelm("""[ "${'$'}1 ${'$'}2 ${'$'}3" = "hooks status --json" ] && echo '{"blockedByPolicy":"disableAllHooks","helmPathOk":false,"installed":true}' || exit 2""")
        val s = manager(helmd.path).status()
        assertEquals(HooksStatus(installed = true, helmPathOk = false, blockedByPolicy = "disableAllHooks"), s)
    }

    @Test
    fun parses_status_json_with_null_policy() = runBlocking {
        val helmd = fakeHelm("""echo '{"blockedByPolicy":null,"helmPathOk":true,"installed":false}'""")
        val m = manager(helmd.path)
        assertEquals(HooksStatus(installed = false, helmPathOk = true, blockedByPolicy = null), m.status())
        assertEquals(m.status(), m.cached.value)
    }

    @Test
    fun status_is_null_when_helm_missing_or_output_garbled() = runBlocking {
        assertNull(manager("", onPath = null).status())
        assertNull(manager(fakeHelm("echo not json").path).status())
        assertNull(manager(fakeHelm("exit 1").path).status())
    }

    @Test
    fun helm_resolved_from_path_when_no_sibling() = runBlocking {
        val bin = File(fakeHelm("""echo '{"helmPathOk":true,"installed":true}'""").parentFile, "helm")
        assertEquals(true, manager("", onPath = bin).status()?.installed)
    }

    @Test
    fun install_success_returns_stdout() = runBlocking {
        val helmd = fakeHelm("echo 'Helm hooks installed.'")
        assertEquals("Helm hooks installed.", manager(helmd.path).install().getOrThrow())
    }

    @Test
    fun install_failure_returns_manual_commands() = runBlocking {
        val helmd = fakeHelm(
            "echo 'error: claude not found' >&2\n" +
                "echo 'Run these commands yourself to finish the install:' >&2\n" +
                "echo 'claude plugin marketplace add /h/claude-plugin' >&2\n" +
                "echo 'claude plugin install helm@helm-local' >&2\nexit 1",
        )
        val r = manager(helmd.path).install()
        assertTrue(r.isFailure)
        val msg = r.exceptionOrNull()!!.message!!
        assertTrue(msg, "claude plugin marketplace add /h/claude-plugin" in msg)
        assertEquals(
            "claude plugin marketplace add /h/claude-plugin\nclaude plugin install helm@helm-local",
            manualCommands(msg),
        )
    }

    @Test
    fun install_without_helm_fails_clearly() = runBlocking {
        val r = manager("", onPath = null).install()
        assertTrue(r.isFailure)
        assertFalse(r.exceptionOrNull()!!.message.isNullOrBlank())
    }

    @Test
    fun uninstall_runs_the_subcommand() = runBlocking {
        val helmd = fakeHelm("""[ "${'$'}2" = uninstall ] && echo gone || exit 1""")
        assertEquals("gone", manager(helmd.path).uninstall().getOrThrow())
    }

    @Test
    fun timeout_is_a_failure() = runBlocking {
        val helmd = fakeHelm("sleep 30")
        val r = manager(helmd.path, timeout = 1.seconds).install()
        assertTrue(r.isFailure)
    }

    @Test
    fun hint_only_when_known_not_installed_and_not_blocked() {
        assertFalse(showTerminalHint(null))
        assertTrue(showTerminalHint(HooksStatus(installed = false, helmPathOk = true, blockedByPolicy = null)))
        assertFalse(showTerminalHint(HooksStatus(installed = true, helmPathOk = true, blockedByPolicy = null)))
        assertFalse(showTerminalHint(HooksStatus(installed = false, helmPathOk = true, blockedByPolicy = "x")))
    }
}
