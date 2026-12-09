package dev.subvisor.jetbrains.toolwindow

import com.intellij.icons.AllIcons
import dev.subvisor.protocol.AgentState
import dev.subvisor.protocol.AgentSummary
import javax.swing.Icon

/** The icon for an agent's state; a waiting approval and a pause in progress take precedence. */
internal fun stateIcon(a: AgentSummary): Icon = when {
    a.pendingApprovals > 0 || a.state == AgentState.AwaitingApproval -> AllIcons.General.Warning
    a.isPausing -> AllIcons.Actions.Pause
    else -> when (a.state) {
        AgentState.Running -> AllIcons.Actions.Execute
        AgentState.Idle, AgentState.Paused -> AllIcons.Actions.Pause
        AgentState.Created -> AllIcons.RunConfigurations.TestNotRan
        AgentState.Completed -> AllIcons.RunConfigurations.TestPassed
        AgentState.Failed -> AllIcons.RunConfigurations.TestFailed
        AgentState.Killed -> AllIcons.RunConfigurations.TestTerminated
        AgentState.Ended -> AllIcons.RunConfigurations.TestIgnored
        AgentState.AwaitingApproval -> AllIcons.General.Warning
    }
}
