//! Agent lifecycle state machine.

use subvisor_protocol::AgentState::{self, *};

/// Whether an agent may move from `from` to `to`. Terminal states allow nothing.
pub fn can_transition(from: AgentState, to: AgentState) -> bool {
    matches!(
        (from, to),
        // Created -> Idle: a terminal session's first event may be `Stop`.
        // Created -> Ended: a terminal session may close before any prompt.
        (Created, Running | Idle | Failed | Killed | Ended)
            | (
                Running,
                AwaitingApproval | Paused | Idle | Completed | Failed | Killed | Ended
            )
            | (AwaitingApproval, Running | Idle | Failed | Killed | Ended)
            | (Paused, Running | Completed | Idle | Failed | Killed | Ended)
            | (Idle, Running | Completed | Failed | Killed | Ended)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [AgentState; 9] = [
        Created,
        Running,
        AwaitingApproval,
        Paused,
        Completed,
        Failed,
        Killed,
        Idle,
        Ended,
    ];

    #[test]
    fn fsm_table() {
        let allowed: &[(AgentState, AgentState)] = &[
            (Created, Running),
            (Created, Failed),
            (Created, Killed),
            (Running, AwaitingApproval),
            (Running, Paused),
            (Running, Completed),
            (Running, Failed),
            (Running, Killed),
            (AwaitingApproval, Running),
            (AwaitingApproval, Failed),
            (AwaitingApproval, Killed),
            (Paused, Running),
            (Paused, Failed),
            (Paused, Killed),
            (Running, Idle),
            (Idle, Running),
            (Idle, Completed),
            (Idle, Failed),
            (Idle, Killed),
            (Idle, Ended),
            (AwaitingApproval, Idle),
            (Running, Ended),
            (AwaitingApproval, Ended),
            (Created, Idle),
            (Created, Ended),
            (Paused, Completed),
            (Paused, Ended),
            (Paused, Idle),
        ];
        for from in ALL {
            for to in ALL {
                assert_eq!(
                    can_transition(from, to),
                    allowed.contains(&(from, to)),
                    "{from:?} -> {to:?}"
                );
            }
        }
        assert!(!can_transition(Completed, Running));
        assert!(!can_transition(Killed, Killed));
        assert!(!can_transition(Created, Paused));
        assert!(!can_transition(Idle, AwaitingApproval));
        for to in ALL {
            assert!(!can_transition(Ended, to), "Ended -> {to:?}");
        }
    }
}
