//! Maps Claude Code `stream-json` lines to Subvisor events. Pure and synchronous.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};
use subvisor_protocol::payloads::{
    Risk, SessionStartedPayload, TextDeltaPayload, ToolCallPayload, ToolResultPayload,
    TurnCompletedPayload,
};
use subvisor_protocol::{EventKind, Usage};

/// One event to emit: kind, payload and optional usage.
pub type Mapped = (EventKind, Value, Option<Usage>);

const OUTPUT_LIMIT: usize = 2048;

/// Risk classification for a Claude Code tool name.
pub fn risk_for(tool: &str) -> Risk {
    match tool {
        "Read" | "Glob" | "Grep" | "LS" | "TodoWrite" => Risk::Low,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "Bash" | "PowerShell" => Risk::High,
        _ => Risk::Medium,
    }
}

/// A background subagent's `system` `task_notification` (ADR-0003 finding
/// 9c).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskNotification {
    /// For a subagent, Claude's `agent_id`.
    pub task_id: String,
    /// `completed`, or another status.
    pub status: String,
    pub summary: String,
}

pub struct Mapper {
    cwd: String,
    cli_version: Option<String>,
    tool_names: HashMap<String, String>,
    outcome: Option<Result<(), String>>,
    /// `system/init` repeats every conversation turn; `session.started` is sent once.
    started: bool,
    results: u64,
    /// `isReplay` user lines: messages from stdin the CLI has consumed.
    replays: u64,
    /// Background subagents in the latest `background_tasks_changed`.
    background_tasks: usize,
    /// Task ids of every background subagent seen.
    subagent_tasks: HashSet<String>,
    /// `task_notification`s not taken yet.
    notifications: Vec<TaskNotification>,
}

impl Mapper {
    pub fn new(cwd: String, cli_version: Option<String>) -> Self {
        Self {
            cwd,
            cli_version,
            tool_names: HashMap::new(),
            outcome: None,
            started: false,
            results: 0,
            replays: 0,
            background_tasks: 0,
            subagent_tasks: HashSet::new(),
            notifications: Vec::new(),
        }
    }

    /// The outcome of the most recent `result` line, if any.
    pub fn outcome(&self) -> Option<Result<(), String>> {
        self.outcome.clone()
    }

    /// Number of `result` lines (completed turns) seen so far.
    pub fn results(&self) -> u64 {
        self.results
    }

    /// Number of user messages the CLI echoed back as consumed
    /// (`--replay-user-messages`, ADR-0003 finding 4b).
    pub fn replays(&self) -> u64 {
        self.replays
    }

    /// Background subagents still running, from the latest `system`
    /// `background_tasks_changed` (ADR-0003 finding 9c): its `tasks` of
    /// `task_type: local_agent`, without `owned_by_subagent: true`. Background
    /// shells (`local_bash`, e.g. a dev server) are not counted: they keep
    /// nothing open, as in M1.
    pub fn background_tasks(&self) -> usize {
        self.background_tasks
    }

    /// The `task_notification`s of background subagents seen since the last
    /// call, oldest first. Each one is followed by a handback turn, unless
    /// Claude Code folds it into a turn under way.
    pub fn take_task_notifications(&mut self) -> Vec<TaskNotification> {
        std::mem::take(&mut self.notifications)
    }

    pub fn map_line(&mut self, line: &str) -> Vec<Mapped> {
        let line = line.trim();
        if line.is_empty() {
            return Vec::new();
        }
        let v: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                tracing::debug!(error = %e, "ignoring non-JSON line from claude");
                return Vec::new();
            }
        };
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "system" => self.system(&v),
            "stream_event" | "assistant" | "user" if is_subagent(&v) => Vec::new(),
            "stream_event" => stream_event(&v),
            "assistant" => self.assistant(&v),
            "user" => self.user(&v),
            "result" => self.result(&v),
            other => {
                tracing::debug!(line_type = other, "ignoring claude line");
                Vec::new()
            }
        }
    }

    fn note_subagent_task(&mut self, v: &Value) {
        if let Some(id) = v.get("task_id").and_then(Value::as_str) {
            self.subagent_tasks.insert(id.to_string());
        }
    }

    fn system(&mut self, v: &Value) -> Vec<Mapped> {
        match v.get("subtype").and_then(Value::as_str) {
            Some("init") if !self.started => {}
            Some("background_tasks_changed") => {
                let tasks = v.get("tasks").and_then(Value::as_array);
                let subagents: Vec<&Value> = tasks
                    .map(|t| t.iter().filter(|t| is_subagent_task(t)).collect())
                    .unwrap_or_default();
                self.background_tasks = subagents.len();
                for t in subagents {
                    self.note_subagent_task(t);
                }
                return Vec::new();
            }
            Some("task_started") if is_subagent_task(v) => {
                self.note_subagent_task(v);
                return Vec::new();
            }
            Some("task_notification")
                if v.get("task_id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| self.subagent_tasks.contains(id)) =>
            {
                let text = |k: &str| {
                    v.get(k)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                };
                let task_id = text("task_id");
                if !task_id.is_empty() {
                    self.notifications.push(TaskNotification {
                        task_id,
                        status: text("status"),
                        summary: text("summary"),
                    });
                }
                return Vec::new();
            }
            _ => return Vec::new(),
        }
        self.started = true;
        let str_of = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let tools = v
            .get("tools")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let payload = SessionStartedPayload {
            session_id: str_of("session_id").unwrap_or_default(),
            model: str_of("model"),
            cwd: str_of("cwd").unwrap_or_else(|| self.cwd.clone()),
            tools,
            cli_version: str_of("claude_code_version").or_else(|| self.cli_version.clone()),
            origin: Default::default(),
            pid: None,
            transcript_path: None,
        };
        vec![(EventKind::SessionStarted, to_value(&payload), None)]
    }

    fn assistant(&mut self, v: &Value) -> Vec<Mapped> {
        let mut out = Vec::new();
        for block in content_blocks(v) {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue; // text already streamed as deltas
            }
            let id = block.get("id").and_then(Value::as_str).unwrap_or_default();
            let name = block
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            self.tool_names.insert(id.to_string(), name.to_string());
            let payload = ToolCallPayload {
                call_id: id.to_string(),
                tool: name.to_string(),
                args: block.get("input").cloned().unwrap_or(Value::Null),
                risk: risk_for(name),
            };
            out.push((EventKind::ToolCallRequested, to_value(&payload), None));
        }
        out
    }

    fn user(&mut self, v: &Value) -> Vec<Mapped> {
        // The echo of a message Subvisor sent; the supervisor already reported it
        // as `message.user`, so it is only counted.
        if v.get("isReplay").and_then(Value::as_bool) == Some(true) {
            self.replays += 1;
            return Vec::new();
        }
        let mut out = Vec::new();
        for block in content_blocks(v) {
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let id = block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let payload = ToolResultPayload {
                call_id: id.to_string(),
                tool: self.tool_names.get(id).cloned().unwrap_or_default(),
                ok: !block
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                output: truncate(&result_text(block.get("content"))),
            };
            out.push((EventKind::ToolCallCompleted, to_value(&payload), None));
        }
        out
    }

    fn result(&mut self, v: &Value) -> Vec<Mapped> {
        let is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(false);
        let subtype = v.get("subtype").and_then(Value::as_str).unwrap_or("");
        let ok = !is_error && subtype == "success";
        self.results += 1;
        self.outcome = Some(if ok {
            Ok(())
        } else {
            let text = v
                .get("result")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(if subtype.is_empty() { "error" } else { subtype });
            Err(text.to_string())
        });
        let n = |k: &str| {
            v.get("usage")
                .and_then(|u| u.get(k))
                .and_then(Value::as_u64)
                .unwrap_or(0)
        };
        let usage = Usage {
            in_tok: n("input_tokens"),
            out_tok: n("output_tokens"),
            cache_tok: n("cache_read_input_tokens") + n("cache_creation_input_tokens"),
            usd: 0.0,
        };
        let payload = json!({
            "reportedCostUsd": v.get("total_cost_usd").cloned().unwrap_or(Value::Null),
            "numTurns": v.get("num_turns").cloned().unwrap_or(Value::Null),
            "durationMs": v.get("duration_ms").cloned().unwrap_or(Value::Null),
        });
        let turn = TurnCompletedPayload {
            ok,
            subtype: subtype.to_string(),
        };
        vec![
            (EventKind::Usage, payload, Some(usage)),
            (EventKind::TurnCompleted, to_value(&turn), None),
        ]
    }
}

/// A background subagent of the session (`task_type: local_agent`), not a
/// task a subagent started itself (`owned_by_subagent`).
fn is_subagent_task(v: &Value) -> bool {
    v.get("task_type").and_then(Value::as_str) == Some("local_agent")
        && v.get("owned_by_subagent").and_then(Value::as_bool) != Some(true)
}

fn is_subagent(v: &Value) -> bool {
    v.get("parent_tool_use_id").is_some_and(|p| !p.is_null())
}

fn stream_event(v: &Value) -> Vec<Mapped> {
    let Some(ev) = v.get("event") else {
        return Vec::new();
    };
    if ev.get("type").and_then(Value::as_str) != Some("content_block_delta") {
        return Vec::new();
    }
    let Some(delta) = ev.get("delta") else {
        return Vec::new();
    };
    let (kind, key) = match delta.get("type").and_then(Value::as_str) {
        Some("text_delta") => (EventKind::MessageDelta, "text"),
        Some("thinking_delta") => (EventKind::ReasoningDelta, "thinking"),
        _ => return Vec::new(),
    };
    let text = delta.get(key).and_then(Value::as_str).unwrap_or_default();
    if text.is_empty() {
        return Vec::new();
    }
    let payload = TextDeltaPayload {
        text: text.to_string(),
    };
    vec![(kind, to_value(&payload), None)]
}

fn content_blocks(v: &Value) -> &[Value] {
    v.get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// `s` cut to 2048 chars plus `"…"` (tool output in event payloads).
pub fn truncate(s: &str) -> String {
    if s.chars().count() <= OUTPUT_LIMIT {
        return s.to_string();
    }
    let mut t: String = s.chars().take(OUTPUT_LIMIT).collect();
    t.push('…');
    t
}

fn to_value<T: serde::Serialize>(p: &T) -> Value {
    serde_json::to_value(p).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use subvisor_protocol::{EventKind, Risk};

    fn one(m: &mut Mapper, v: serde_json::Value) -> Vec<Mapped> {
        m.map_line(&v.to_string())
    }

    #[test]
    fn maps_init_to_session_started() {
        let mut m = Mapper::new("/w".into(), Some("1.0.0".into()));
        let out = one(
            &mut m,
            json!({"type":"system","subtype":"init","session_id":"s1","model":"m","cwd":"/w","tools":["Read","Bash"],"claude_code_version":"2.1.332"}),
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, EventKind::SessionStarted);
        assert_eq!(
            out[0].1,
            json!({"sessionId":"s1","model":"m","cwd":"/w","tools":["Read","Bash"],"cliVersion":"2.1.332","origin":"subvisor"})
        );
        // A conversation re-sends init every turn; only the first is reported.
        assert!(
            one(
                &mut m,
                json!({"type":"system","subtype":"init","session_id":"s1","tools":[]}),
            )
            .is_empty()
        );
        // Falls back to the --version value when init lacks it.
        let mut m = Mapper::new("/w".into(), Some("1.0.0".into()));
        let out = one(
            &mut m,
            json!({"type":"system","subtype":"init","session_id":"s1","tools":[]}),
        );
        assert_eq!(out[0].1["cliVersion"], "1.0.0");
        assert_eq!(out[0].1["cwd"], "/w");
        // Other system subtypes are ignored.
        assert!(one(&mut m, json!({"type":"system","subtype":"hook_started"})).is_empty());
    }

    #[test]
    fn maps_text_and_thinking_deltas() {
        let mut m = Mapper::new("/w".into(), None);
        let t = one(
            &mut m,
            json!({"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"hi"}}}),
        );
        assert_eq!(t[0].0, EventKind::MessageDelta);
        assert_eq!(t[0].1, json!({"text":"hi"}));
        let r = one(
            &mut m,
            json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"hmm"}}}),
        );
        assert_eq!(r[0].0, EventKind::ReasoningDelta);
        assert_eq!(r[0].1, json!({"text":"hmm"}));
        // Empty deltas are dropped.
        assert!(
            one(
                &mut m,
                json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":""}}}),
            )
            .is_empty()
        );
        assert!(
            one(
                &mut m,
                json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":""}}}),
            )
            .is_empty()
        );
        // Subagent traffic is skipped.
        let s = one(
            &mut m,
            json!({"type":"stream_event","parent_tool_use_id":"toolu_x","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"sub"}}}),
        );
        assert!(s.is_empty());
        // Non-delta stream events are ignored.
        assert!(
            one(
                &mut m,
                json!({"type":"stream_event","event":{"type":"message_start"}})
            )
            .is_empty()
        );
    }

    #[test]
    fn maps_tool_use_and_result_with_lookup() {
        let mut m = Mapper::new("/w".into(), None);
        let req = one(
            &mut m,
            json!({"type":"assistant","message":{"content":[
                {"type":"text","text":"ignored"},
                {"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"a"}},
                {"type":"tool_use","id":"t2","name":"Bash","input":{"command":"ls"}}]}}),
        );
        assert_eq!(req.len(), 2);
        assert_eq!(req[0].0, EventKind::ToolCallRequested);
        assert_eq!(
            req[0].1,
            json!({"callId":"t1","tool":"Read","args":{"file_path":"a"},"risk":"low"})
        );
        assert_eq!(req[1].1["risk"], "high");
        let done = one(
            &mut m,
            json!({"type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]},
                {"type":"tool_result","tool_use_id":"t2","content":"boom","is_error":true}]}}),
        );
        assert_eq!(done.len(), 2);
        assert_eq!(done[0].0, EventKind::ToolCallCompleted);
        assert_eq!(
            done[0].1,
            json!({"callId":"t1","tool":"Read","ok":true,"output":"a\nb"})
        );
        assert_eq!(done[1].1["tool"], "Bash");
        assert_eq!(done[1].1["ok"], false);
        // Long output is truncated to 2048 chars plus an ellipsis.
        let long = "x".repeat(5000);
        let d = one(
            &mut m,
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":long}]}}),
        );
        let out = d[0].1["output"].as_str().unwrap();
        assert_eq!(out.chars().count(), 2049);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn replayed_user_messages_are_counted_not_mapped() {
        let mut m = Mapper::new("/w".into(), None);
        let replay = json!({"type":"user","message":{"role":"user","content":"do it"},"isReplay":true,"parent_tool_use_id":null,"session_id":"s"});
        assert!(one(&mut m, replay.clone()).is_empty());
        assert!(one(&mut m, replay).is_empty());
        assert_eq!(m.replays(), 2);
        // A tool result is a `user` line without `isReplay`: mapped, not counted.
        one(
            &mut m,
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Read","input":{}}]}}),
        );
        let done = one(
            &mut m,
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"x"}]}}),
        );
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].0, EventKind::ToolCallCompleted);
        assert_eq!(m.replays(), 2);
        // `isReplay: false` is not a replay.
        one(
            &mut m,
            json!({"type":"user","message":{"content":"x"},"isReplay":false}),
        );
        assert_eq!(m.replays(), 2);
        assert_eq!(m.results(), 0);
    }

    #[test]
    fn ignores_assistant_text_blocks() {
        let mut m = Mapper::new("/w".into(), None);
        let out = one(
            &mut m,
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"hello"}]}}),
        );
        assert!(out.is_empty());
    }

    #[test]
    fn maps_result_success_to_usage_and_ok() {
        let mut m = Mapper::new("/w".into(), None);
        assert!(m.outcome().is_none());
        let out = one(
            &mut m,
            json!({"type":"result","subtype":"success","is_error":false,"result":"ok","num_turns":3,"duration_ms":99,"total_cost_usd":0.5,
                "usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":3,"cache_creation_input_tokens":2}}),
        );
        assert_eq!(out[0].0, EventKind::Usage);
        let u = out[0].2.clone().unwrap();
        assert_eq!((u.in_tok, u.out_tok, u.cache_tok, u.usd), (10, 5, 5, 0.0));
        assert_eq!(
            out[0].1,
            json!({"reportedCostUsd":0.5,"numTurns":3,"durationMs":99})
        );
        assert_eq!(out[1].0, EventKind::TurnCompleted);
        assert_eq!(out[1].1, json!({"ok": true, "subtype": "success"}));
        assert!(out[1].2.is_none());
        assert_eq!(m.outcome(), Some(Ok(())));
    }

    #[test]
    fn later_result_replaces_outcome() {
        let mut m = Mapper::new("/w".into(), None);
        let out = one(
            &mut m,
            json!({"type":"result","subtype":"error_during_execution","is_error":true,"result":"it broke","usage":{}}),
        );
        assert_eq!(
            out[1].1,
            json!({"ok": false, "subtype": "error_during_execution"})
        );
        one(
            &mut m,
            json!({"type":"result","subtype":"success","is_error":false,"usage":{}}),
        );
        assert_eq!(m.outcome(), Some(Ok(())));
    }

    #[test]
    fn maps_result_error_to_err() {
        let mut m = Mapper::new("/w".into(), None);
        one(
            &mut m,
            json!({"type":"result","subtype":"error_during_execution","is_error":true,"result":"it broke","usage":{}}),
        );
        assert_eq!(m.outcome(), Some(Err("it broke".to_string())));
        let mut m = Mapper::new("/w".into(), None);
        one(
            &mut m,
            json!({"type":"result","subtype":"error_max_turns","is_error":true,"usage":{}}),
        );
        assert_eq!(m.outcome(), Some(Err("error_max_turns".to_string())));
    }

    #[test]
    fn ignores_unknown_and_garbage_lines() {
        let mut m = Mapper::new("/w".into(), None);
        assert!(m.map_line("not json").is_empty());
        assert!(m.map_line("").is_empty());
        assert!(m.map_line("{\"type\":\"mystery\"}").is_empty());
        assert!(m.map_line("{\"type\":\"rate_limit_event\"}").is_empty());
        assert!(m.map_line("{\"no_type\":1}").is_empty());
        assert!(m.outcome().is_none());
    }

    /// `background_tasks_changed` carries the live task list (finding 9c):
    /// the count follows the latest one, counting background subagents only
    /// (ruling R11): no background shell, nor a task a subagent owns.
    #[test]
    fn mapper_counts_background_tasks() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude_code/background_subagent.jsonl");
        let text = std::fs::read_to_string(path).unwrap();
        let mut m = Mapper::new("/w".into(), None);
        let mut counts = Vec::new();
        let mut notes = Vec::new();
        for line in text.lines() {
            let before = m.background_tasks();
            m.map_line(line);
            if m.background_tasks() != before {
                counts.push(m.background_tasks());
            }
            notes.extend(m.take_task_notifications());
        }
        assert_eq!(counts, vec![1, 0]);
        assert_eq!(m.background_tasks(), 0);
        assert_eq!(m.results(), 2);
        // The subagent's own background Bash (`owned_by_subagent`) is not reported.
        let notify = |id: &str| json!({"type":"system","subtype":"task_notification","task_id":id,"status":"completed","summary":"s"});
        assert_eq!(
            notes,
            vec![TaskNotification {
                task_id: "afd34d4195ba58e55".into(),
                status: "completed".into(),
                summary: "done A".into(),
            }]
        );

        let changed = |tasks: Value| json!({"type":"system","subtype":"background_tasks_changed","tasks":tasks});
        one(
            &mut m,
            changed(json!([
                {"task_id":"a1","task_type":"local_agent"},
                {"task_id":"b1","task_type":"local_bash","owned_by_subagent":true},
                {"task_id":"b2","task_type":"local_bash","owned_by_subagent":false}
            ])),
        );
        assert_eq!(m.background_tasks(), 1);
        one(
            &mut m,
            changed(json!([{"task_id":"b2","task_type":"local_bash"}])),
        );
        assert_eq!(m.background_tasks(), 0);
        // Only a background subagent's notification is reported.
        one(&mut m, notify("b2"));
        one(&mut m, notify("zz"));
        one(&mut m, notify("a1"));
        let got: Vec<String> = m
            .take_task_notifications()
            .into_iter()
            .map(|n| n.task_id)
            .collect();
        assert_eq!(got, vec!["a1".to_string()]);
        // A malformed list counts as none.
        one(&mut m, changed(json!("x")));
        assert_eq!(m.background_tasks(), 0);
    }

    #[test]
    fn risk_table() {
        assert_eq!(risk_for("Read"), Risk::Low);
        assert_eq!(risk_for("TodoWrite"), Risk::Low);
        assert_eq!(risk_for("Bash"), Risk::High);
        assert_eq!(risk_for("Write"), Risk::High);
        assert_eq!(risk_for("mcp__x__y"), Risk::Medium);
        assert_eq!(risk_for("WebFetch"), Risk::Medium);
        assert_eq!(risk_for("Task"), Risk::Medium);
    }
}
