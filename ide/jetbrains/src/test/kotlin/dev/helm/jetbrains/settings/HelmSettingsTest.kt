package dev.helm.jetbrains.settings

import com.intellij.util.xmlb.XmlSerializer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test

class HelmSettingsTest {
    @Test
    fun defaults() {
        val s = HelmSettings().state
        assertEquals("", s.helmdPath)
        assertFalse(s.autoStart)
        assertEquals("", s.defaultModel)
        assertFalse(s.showAllProjects)
    }

    @Test
    fun settings_roundtrip() {
        val a = HelmSettings()
        a.helmdPath = "/opt/helmd"
        a.autoStart = true
        a.defaultModel = "opus"
        a.showAllProjects = true
        val xml = XmlSerializer.serialize(a.state)

        val b = HelmSettings()
        b.loadState(XmlSerializer.deserialize(xml, HelmSettings.State::class.java))
        assertEquals("/opt/helmd", b.helmdPath)
        assertEquals(true, b.autoStart)
        assertEquals("opus", b.defaultModel)
        assertEquals(true, b.showAllProjects)
    }

    @Test
    fun show_all_projects_publishes_changes() {
        val s = HelmSettings()
        assertEquals(false, s.showAllProjectsFlow.value)
        s.showAllProjects = true
        assertEquals(true, s.showAllProjectsFlow.value)

        val loaded = HelmSettings.State().apply { showAllProjects = false }
        s.loadState(loaded)
        assertEquals(false, s.showAllProjectsFlow.value)
    }
}
