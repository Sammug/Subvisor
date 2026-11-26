//! Agent lifecycle state machine.

use helm_protocol::AgentState::{self, *};

/// Whether an agent may move from `from` to `to`. Terminal states allow nothing.
pub fn can_transition(from: AgentState, to: AgentState) -> bool {
    matches!(
        (from, to),
        (Created, Running | Failed | Killed)
            | (
                Running,
                AwaitingApproval | Paused | Completed | Failed | Killed
            )
            | (AwaitingApproval | Paused, Running | Failed | Killed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [AgentState; 7] = [
        Created,
        Running,
        AwaitingApproval,
        Paused,
        Completed,
        Failed,
        Killed,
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
    }
}
