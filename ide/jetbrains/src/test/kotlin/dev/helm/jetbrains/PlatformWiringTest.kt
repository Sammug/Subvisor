package dev.helm.jetbrains

import com.intellij.openapi.actionSystem.ActionManager
import com.intellij.notification.NotificationGroupManager
import com.intellij.openapi.application.ApplicationManager
import dev.helm.jetbrains.approvals.ApprovalCards
import dev.helm.jetbrains.approvals.ApprovalNotifier
import dev.helm.jetbrains.approvals.EditRefresher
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
        assertNotNull(app.getService(ApprovalCards::class.java))
        assertNotNull(app.getService(EditRefresher::class.java))
        assertNotNull(project.getService(ApprovalNotifier::class.java))
        assertNotNull(NotificationGroupManager.getInstance().getNotificationGroup("Helm approvals"))
    }
}
