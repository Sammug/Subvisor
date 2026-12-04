package dev.helm.jetbrains

import com.intellij.openapi.actionSystem.ActionManager
import com.intellij.openapi.application.ApplicationManager
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import dev.helm.jetbrains.daemon.DaemonLauncher
import dev.helm.jetbrains.rpc.ConnState
import dev.helm.jetbrains.rpc.HelmConnection
import dev.helm.jetbrains.settings.HelmSettings

/** The platform can instantiate the services (their constructors are `internal` + a platform one) and sees plugin.xml. */
class PlatformWiringTest : BasePlatformTestCase() {
    fun testServicesAndActionsAreRegistered() {
        val app = ApplicationManager.getApplication()
        assertTrue(app.getService(HelmConnection::class.java).state.value is ConnState)
        assertNotNull(app.getService(DaemonLauncher::class.java))
        assertNotNull(app.getService(HelmSettings::class.java))
        for (id in listOf("Helm.Menu", "Helm.Start", "Helm.Stop", "Helm.Open", "Helm.ConnectTerminal", "Helm.DisconnectTerminal")) {
            assertNotNull(id, ActionManager.getInstance().getAction(id))
        }
    }
}
