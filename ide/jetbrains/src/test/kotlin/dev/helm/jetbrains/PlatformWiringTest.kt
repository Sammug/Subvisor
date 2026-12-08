package dev.helm.jetbrains

import com.intellij.openapi.actionSystem.ActionManager
import com.intellij.openapi.actionSystem.DefaultActionGroup
import com.intellij.notification.NotificationDisplayType
import com.intellij.notification.NotificationGroupManager
import com.intellij.openapi.application.ApplicationManager
import dev.helm.jetbrains.approvals.ApprovalCards
import dev.helm.jetbrains.approvals.ApprovalNotifier
import dev.helm.jetbrains.approvals.EditRefresher
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import dev.helm.jetbrains.daemon.DaemonLauncher
import dev.helm.jetbrains.dispatch.GitBranch
import dev.helm.jetbrains.dispatch.HelmGitInfo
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
        assertNotNull(app.getService(ApprovalNotifier::class.java))
        // Sticky: an approval waits for an answer, it shouldn't fade away after a few seconds.
        assertEquals(
            NotificationDisplayType.STICKY_BALLOON,
            NotificationGroupManager.getInstance().getNotificationGroup("Helm approvals")!!.displayType,
        )
    }

    fun testSendToHelmIsInThePopupsAndGitInfoIsRegistered() {
        val am = ActionManager.getInstance()
        val action = am.getAction("Helm.SendToHelm")
        assertEquals("Send to Helm…", action.templatePresentation.text)
        for (group in listOf("EditorPopupMenu", "ProjectViewPopupMenu", "ProblemsView.ToolWindow.TreePopup")) {
            val children = (am.getAction(group) as DefaultActionGroup).getChildren(am)
            assertTrue(group, children.any { it === action })
        }
        // Git4Idea is loaded in tests, so helm-git.xml is too.
        assertTrue(HelmGitInfo.EP.extensionList.any { it is GitBranch })
    }

    fun testAgentTreeActionsAreRegisteredWithTheirCopy() {
        val am = ActionManager.getInstance()
        val expected = mapOf(
            "Helm.Pause" to "Pause", "Helm.Resume" to "Resume", "Helm.StopAgent" to "Stop", "Helm.ViewResult" to "View Result",
            "Helm.PauseAll" to "Pause All", "Helm.ResumeAll" to "Resume All", "Helm.OpenBoard" to "Open as Board",
        )
        val group = am.getAction("Helm.AgentTree") as DefaultActionGroup
        for ((id, text) in expected) {
            val action = am.getAction(id)
            assertNotNull(id, action)
            assertEquals(id, text, action.templatePresentation.text)
            assertTrue(id, group.getChildren(am).any { it === action })
        }
    }

    /** A toolbar button without an icon renders blank. */
    fun testEveryAgentTreeActionHasAnIcon() {
        val am = ActionManager.getInstance()
        val group = am.getAction("Helm.AgentTree") as DefaultActionGroup
        val actions = group.getChildren(am).filter { it !is com.intellij.openapi.actionSystem.Separator }
        assertEquals(7, actions.size)
        for (action in actions) {
            assertNotNull(am.getId(action), action.templatePresentation.icon)
        }
    }
}
