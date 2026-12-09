package dev.subvisor.jetbrains.approvals

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Which open project gets an approval's one balloon; projects are plain names here. */
class ApprovalNotifierTest {
    private val projects = listOf("app", "lib")

    @Test
    fun one_balloon_across_projects() {
        // "Show agents from all projects" on: both windows list the agent; only one balloon, in the focused one.
        assertEquals("lib", balloonProject(projects, shows = { false }, lists = { true }, lastFocused = "lib"))
        assertEquals("app", balloonProject(projects, shows = { false }, lists = { true }, lastFocused = null))
        // Only one window lists it: that one, even if the other is focused.
        assertEquals("lib", balloonProject(projects, shows = { false }, lists = { it == "lib" }, lastFocused = "app"))
    }

    @Test
    fun no_balloon_when_shown_in_any_window() {
        assertNull(balloonProject(projects, shows = { it == "lib" }, lists = { it == "app" }, lastFocused = "app"))
        assertNull(balloonProject(emptyList<String>(), shows = { false }, lists = { true }, lastFocused = null))
    }

    @Test
    fun agent_outside_every_project_still_gets_one_balloon() {
        assertEquals("lib", balloonProject(projects, shows = { false }, lists = { false }, lastFocused = "lib"))
        assertEquals("app", balloonProject(projects, shows = { false }, lists = { false }, lastFocused = null))
        // A focused frame of a project that isn't open any more doesn't count.
        assertEquals("app", balloonProject(projects, shows = { false }, lists = { false }, lastFocused = "closed"))
    }

    /** The balloon shows what the card shows: the command (escaped) and, for Bash, its description. */
    @Test
    fun balloon_body_has_target_and_bash_description() {
        assertEquals("rm -rf build &amp;&amp; ls<br>Clean the build", balloonContent(CardText("t", "rm -rf build && ls", "Clean the build")))
        assertEquals("/p/A.kt", balloonContent(CardText("t", "/p/A.kt", null)))
        assertEquals("ls", balloonContent(CardText("t", "ls", "")))
    }

    @Test
    fun seen_once_per_approval() {
        val seen = SeenOnce(max = 2)
        assertTrue(seen.firstTime("ap_1"))
        // A reconnect re-lists it: not again.
        assertFalse(seen.firstTime("ap_1"))
        assertTrue(seen.firstTime("ap_2"))
        assertTrue(seen.firstTime("ap_3")) // bounded: ap_1 forgotten
        assertFalse(seen.firstTime("ap_3"))
    }
}
