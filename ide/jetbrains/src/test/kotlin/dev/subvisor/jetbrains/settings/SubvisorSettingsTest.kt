package dev.subvisor.jetbrains.settings

import com.intellij.util.xmlb.XmlSerializer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test

class SubvisorSettingsTest {
    @Test
    fun defaults() {
        val s = SubvisorSettings().state
        assertEquals("", s.subvisorPath)
        assertFalse(s.autoStart)
        assertEquals("", s.defaultModel)
        assertFalse(s.showAllProjects)
    }

    @Test
    fun settings_roundtrip() {
        val a = SubvisorSettings()
        a.subvisorPath = "/opt/subvisor"
        a.autoStart = true
        a.defaultModel = "opus"
        a.showAllProjects = true
        val xml = XmlSerializer.serialize(a.state)

        val b = SubvisorSettings()
        b.loadState(XmlSerializer.deserialize(xml, SubvisorSettings.State::class.java))
        assertEquals("/opt/subvisor", b.subvisorPath)
        assertEquals(true, b.autoStart)
        assertEquals("opus", b.defaultModel)
        assertEquals(true, b.showAllProjects)
    }

    @Test
    fun show_all_projects_publishes_changes() {
        val s = SubvisorSettings()
        assertEquals(false, s.showAllProjectsFlow.value)
        s.showAllProjects = true
        assertEquals(true, s.showAllProjectsFlow.value)

        val loaded = SubvisorSettings.State().apply { showAllProjects = false }
        s.loadState(loaded)
        assertEquals(false, s.showAllProjectsFlow.value)
    }
}
