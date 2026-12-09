package dev.subvisor.jetbrains

import com.intellij.openapi.actionSystem.ActionManager
import com.intellij.openapi.actionSystem.DefaultActionGroup
import com.intellij.notification.NotificationDisplayType
import com.intellij.notification.NotificationGroupManager
import com.intellij.openapi.application.ApplicationManager
import dev.subvisor.jetbrains.approvals.ApprovalCards
import dev.subvisor.jetbrains.approvals.ApprovalNotifier
import dev.subvisor.jetbrains.approvals.EditRefresher
import com.intellij.testFramework.fixtures.BasePlatformTestCase
import dev.subvisor.jetbrains.daemon.DaemonLauncher
import dev.subvisor.jetbrains.dispatch.GitBranch
import dev.subvisor.jetbrains.dispatch.SubvisorGitInfo
import dev.subvisor.jetbrains.rpc.ConnState
import dev.subvisor.jetbrains.rpc.SubvisorConnection
import dev.subvisor.jetbrains.settings.SubvisorSettings

/** The platform can instantiate the services (their constructors are `internal` + a platform one) and sees plugin.xml. */
class PlatformWiringTest : BasePlatformTestCase() {
    fun testServicesAndActionsAreRegistered() {
        val app = ApplicationManager.getApplication()
        assertTrue(app.getService(SubvisorConnection::class.java).state.value is ConnState)
        assertNotNull(app.getService(DaemonLauncher::class.java))
        assertNotNull(app.getService(SubvisorSettings::class.java))
        for (id in listOf("Subvisor.Menu", "Subvisor.Start", "Subvisor.Stop", "Subvisor.Open", "Subvisor.ConnectTerminal", "Subvisor.DisconnectTerminal")) {
            assertNotNull(id, ActionManager.getInstance().getAction(id))
        }
        assertNotNull(app.getService(ApprovalCards::class.java))
        assertNotNull(app.getService(EditRefresher::class.java))
        assertNotNull(app.getService(ApprovalNotifier::class.java))
        // Sticky: an approval waits for an answer, it shouldn't fade away after a few seconds.
        assertEquals(
            NotificationDisplayType.STICKY_BALLOON,
            NotificationGroupManager.getInstance().getNotificationGroup("Subvisor approvals")!!.displayType,
        )
    }

    fun testSendToSubvisorIsInThePopupsAndGitInfoIsRegistered() {
        val am = ActionManager.getInstance()
        val action = am.getAction("Subvisor.SendToSubvisor")
        assertEquals("Send to Subvisor…", action.templatePresentation.text)
        for (group in listOf("EditorPopupMenu", "ProjectViewPopupMenu", "ProblemsView.ToolWindow.TreePopup")) {
            val children = (am.getAction(group) as DefaultActionGroup).getChildren(am)
            assertTrue(group, children.any { it === action })
        }
        // Git4Idea is loaded in tests, so subvisor-git.xml is too.
        assertTrue(SubvisorGitInfo.EP.extensionList.any { it is GitBranch })
    }

    fun testAgentTreeActionsAreRegisteredWithTheirCopy() {
        val am = ActionManager.getInstance()
        val expected = mapOf(
            "Subvisor.Pause" to "Pause", "Subvisor.Resume" to "Resume", "Subvisor.StopAgent" to "Stop", "Subvisor.ViewResult" to "View Result",
            "Subvisor.PauseAll" to "Pause All", "Subvisor.ResumeAll" to "Resume All", "Subvisor.OpenBoard" to "Open as Board",
        )
        val group = am.getAction("Subvisor.AgentTree") as DefaultActionGroup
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
        val group = am.getAction("Subvisor.AgentTree") as DefaultActionGroup
        val actions = group.getChildren(am).filter { it !is com.intellij.openapi.actionSystem.Separator }
        assertEquals(7, actions.size)
        for (action in actions) {
            assertNotNull(am.getId(action), action.templatePresentation.icon)
        }
    }
}
