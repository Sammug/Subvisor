//! Human-readable event formatting for the CLI.

use chrono::{FixedOffset, Local};
use serde_json::Value;
use subvisor_protocol::{Event, EventKind};

/// `#{seq} {HH:MM:SS} {agent_id} {kind} {summary}` with local-time stamps.
pub fn format_event(e: &Event) -> String {
    let offset = *Local::now().offset();
    format_event_with_tz(e, &offset)
}

pub(crate) fn format_event_with_tz(e: &Event, tz: &FixedOffset) -> String {
    let kind = serde_json::to_value(e.kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let time = e.ts.with_timezone(tz).format("%H:%M:%S");
    let head = format!("#{} {} {} {}", e.seq, time, e.agent_id, kind);
    let summary = summarize(e);
    if summary.is_empty() {
        head
    } else {
        format!("{head} {summary}")
    }
}

/// Cut to at most `max` chars, appending `…` when something was removed.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(max).collect();
        t.push('…');
        t
    }
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn summarize(e: &Event) -> String {
    let p = &e.payload;
    match e.kind {
        EventKind::MessageDelta | EventKind::ReasoningDelta => truncate(
            &str_field(p, "text")
                .unwrap_or_default()
                .replace('\n', "\\n"),
            80,
        ),
        EventKind::ToolCallRequested | EventKind::ToolCallApproved | EventKind::ToolCallDenied => {
            let tool = str_field(p, "tool").unwrap_or_default();
            let args = p.get("args").unwrap_or(&Value::Null);
            let target = ["file_path", "path", "command"]
                .iter()
                .find_map(|k| str_field(args, k))
                .map(|t| truncate(t, 60));
            match target {
                Some(t) => format!("{tool} {t}"),
                None => tool.to_owned(),
            }
        }
        EventKind::ToolCallCompleted => {
            if p.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                "ok".to_owned()
            } else {
                format!(
                    "error: {}",
                    truncate(str_field(p, "output").unwrap_or_default(), 60)
                )
            }
        }
        EventKind::State => {
            let state = str_field(p, "state").unwrap_or_default();
            match str_field(p, "reason") {
                Some(r) => format!("{state} ({r})"),
                None => state.to_owned(),
            }
        }
        EventKind::MessageUser | EventKind::MessageInjected => truncate(
            &str_field(p, "text")
                .unwrap_or_default()
                .replace('\n', "\\n"),
            80,
        ),
        EventKind::ApprovalRequested => {
            let tool = str_field(p, "toolName").unwrap_or_default();
            match str_field(p, "filePath") {
                Some(f) => format!("{tool} {}", truncate(f, 60)),
                None => tool.to_owned(),
            }
        }
        EventKind::ApprovalResolved => format!(
            "{} by {}",
            str_field(p, "decision").unwrap_or_default(),
            str_field(p, "by").unwrap_or_default()
        ),
        EventKind::TurnCompleted => str_field(p, "subtype").unwrap_or_default().to_owned(),
        EventKind::SessionEnded => str_field(p, "reason").unwrap_or_default().to_owned(),
        EventKind::Error => str_field(p, "message").unwrap_or_default().to_owned(),
        EventKind::Usage => e
            .usage
            .as_ref()
            .map(|u| format!("in={} out={}", u.in_tok, u.out_tok))
            .unwrap_or_default(),
        EventKind::SessionStarted => format!(
            "{} {}",
            str_field(p, "model").unwrap_or("-"),
            str_field(p, "sessionId").unwrap_or_default()
        ),
        EventKind::FileEditProposed => str_field(p, "path").unwrap_or_default().to_owned(),
        EventKind::SubagentStarted => str_field(p, "description").unwrap_or_default().to_owned(),
        EventKind::SubagentResult => truncate(
            &str_field(p, "text")
                .unwrap_or_default()
                .replace('\n', "\\n"),
            80,
        ),
        EventKind::PauseRequested => str_field(p, "deadline").unwrap_or_default().to_owned(),
        EventKind::PauseReleased => str_field(p, "reason").unwrap_or_default().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use serde_json::{Value, json};
    use subvisor_protocol::{Event, EventKind, Usage};

    use super::*;

    fn ev(kind: EventKind, payload: Value, usage: Option<Usage>) -> Event {
        Event {
            v: 1,
            seq: 7,
            ts: Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap(),
            agent_id: "ag_1".into(),
            task_id: None,
            provider: "fake".into(),
            model: None,
            kind,
            payload,
            usage,
        }
    }

    fn fmt(e: &Event) -> String {
        format_event_with_tz(e, &FixedOffset::east_opt(0).unwrap())
    }

    #[test]
    fn session_started() {
        let e = ev(
            EventKind::SessionStarted,
            json!({"sessionId":"s1","model":"m1","cwd":"/x","tools":[]}),
            None,
        );
        assert_eq!(fmt(&e), "#7 03:04:05 ag_1 session.started m1 s1");
    }

    #[test]
    fn message_delta_escapes_newlines_and_truncates() {
        let e = ev(EventKind::MessageDelta, json!({"text":"tick 1\n"}), None);
        assert_eq!(fmt(&e), "#7 03:04:05 ag_1 message.delta tick 1\\n");
        let long = "a".repeat(100);
        let e = ev(EventKind::MessageDelta, json!({ "text": long }), None);
        let want = format!("#7 03:04:05 ag_1 message.delta {}…", "a".repeat(80));
        assert_eq!(fmt(&e), want);
    }

    #[test]
    fn tool_requested_prefers_file_path_then_path_then_command() {
        let mk = |args: Value| {
            ev(
                EventKind::ToolCallRequested,
                json!({"callId":"c","tool":"Edit","args":args,"risk":"low"}),
                None,
            )
        };
        assert_eq!(
            fmt(&mk(json!({"file_path":"/a","path":"/b","command":"c"}))),
            "#7 03:04:05 ag_1 tool_call.requested Edit /a"
        );
        assert_eq!(
            fmt(&mk(json!({"path":"/b","command":"c"}))),
            "#7 03:04:05 ag_1 tool_call.requested Edit /b"
        );
        assert_eq!(
            fmt(&mk(json!({"command":"ls"}))),
            "#7 03:04:05 ag_1 tool_call.requested Edit ls"
        );
        let long = "p".repeat(70);
        assert_eq!(
            fmt(&mk(json!({ "command": long }))),
            format!(
                "#7 03:04:05 ag_1 tool_call.requested Edit {}…",
                "p".repeat(60)
            )
        );
    }

    #[test]
    fn tool_completed_ok_and_error() {
        let ok = ev(
            EventKind::ToolCallCompleted,
            json!({"callId":"c","tool":"Bash","ok":true,"output":"x"}),
            None,
        );
        assert_eq!(fmt(&ok), "#7 03:04:05 ag_1 tool_call.completed ok");
        let bad = ev(
            EventKind::ToolCallCompleted,
            json!({"callId":"c","tool":"Bash","ok":false,"output":"boom"}),
            None,
        );
        assert_eq!(
            fmt(&bad),
            "#7 03:04:05 ag_1 tool_call.completed error: boom"
        );
    }

    #[test]
    fn state_with_and_without_reason() {
        let e = ev(EventKind::State, json!({"state":"running"}), None);
        assert_eq!(fmt(&e), "#7 03:04:05 ag_1 state running");
        let e = ev(
            EventKind::State,
            json!({"state":"failed","reason":"oops"}),
            None,
        );
        assert_eq!(fmt(&e), "#7 03:04:05 ag_1 state failed (oops)");
    }

    #[test]
    fn error_and_usage() {
        let e = ev(EventKind::Error, json!({"message":"bad"}), None);
        assert_eq!(fmt(&e), "#7 03:04:05 ag_1 error bad");
        let u = Usage {
            in_tok: 3,
            out_tok: 4,
            cache_tok: 0,
            usd: 0.0,
        };
        let e = ev(EventKind::Usage, json!({}), Some(u));
        assert_eq!(fmt(&e), "#7 03:04:05 ag_1 usage in=3 out=4");
    }

    #[test]
    fn timezone_offset_applies() {
        let e = ev(EventKind::State, json!({"state":"running"}), None);
        let tz = FixedOffset::east_opt(3600).unwrap();
        assert_eq!(
            format_event_with_tz(&e, &tz),
            "#7 04:04:05 ag_1 state running"
        );
    }
}
