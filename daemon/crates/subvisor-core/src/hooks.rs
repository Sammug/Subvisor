//! `hook.report`: Claude Code hook events relayed by `subvisor hook`.
//!
//! Subvisor-run agents (`subvisorAgentId` set) need hooks for approvals and for
//! their subagents: their stream-json output carries the main thread. Their
//! requests wait for a client's answer, except that one dispatched by a
//! client that cannot answer approvals (`subvisor run`) gets no decision at once
//! (a denial) while no approvals-capable client is connected (see
//! [`Supervisor::dispatch_from`]). `SubagentStart`, `SubagentStop` and tool
//! hooks fired inside a subagent drive that subagent, with the Subvisor agent as
//! its session, as for a terminal session; the main thread's `PreToolUse` is
//! held while Pause All holds it, and an Agent/Task call it makes is pending
//! for the subagent it starts. A permission request made inside a subagent
//! is that subagent's approval. Every other hook of theirs is ignored.
//! Terminal sessions
//! (`subvisorAgentId` absent) are registered and driven from their hooks, and
//! their permission requests go to the IDE first while the terminal prompt
//! stays open (ADR-0003 decision 2). A terminal answer is recognised by a
//! matching `PostToolUse`/`PermissionDenied`, by `Stop`, or by the hook's
//! connection dropping. A terminal session's `Stop` delivers its queued
//! messages and its `PreToolUse` carries a soft stop (see [`crate::terminal`]);
//! both answer at once. Hooks fired inside a subagent (`agent_id` set),
//! `SubagentStart` and `SubagentStop` drive that subagent as an agent of its
//! own (see [`crate::subagents`]). A `PreToolUse` of a paused subagent or
//! session main thread answers with a hold instead (see [`crate::holds`]).
//! A permission request matched to a subagent's `PreToolUse` is that
//! subagent's approval, and leaves the session's state alone. A prompt that
//! hands a background subagent's result back is labelled with it.
//!
//! A session whose hooks carry no template version (`hooksTemplate`: it
//! loaded an M1-era template, without `SubagentStart`/`SubagentStop` and
//! with a 10 s `PreToolUse` timeout) is handled exactly as in M1 (spec §6):
//! no subagent is registered or routed by `agent_id`, its tool calls stay on
//! the session's log, and nothing is held or linked to an Agent/Task call.
//!
//! Each hook's work runs in a detached task: the server may abort a request
//! whose connection closed, and that must not cut a state change or an
//! approval's events short.

use std::sync::Arc;

use serde_json::{Value, json};
use subvisor_adapters::claude_code::mapper::{risk_for, truncate};
use subvisor_protocol::payloads::{ToolCallPayload, ToolResultPayload};
use subvisor_protocol::rpc::{HookReportParams, HookReportResult};
use subvisor_protocol::{AgentOrigin, ApprovalDecision, ApprovalResolver, EventKind};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::RequestCtx;
use crate::approvals::{ApprovalOutcome, NewApproval, Registration, WaitPolicy};
use crate::holds::PreTool;
use crate::subagents::subagent_id;
use crate::supervisor::{
    ApprovalGate, Supervisor, TERMINAL_AGENT_PREFIX, TerminalInfo, ToolUse, valid_session_id,
};

const PERMISSION_REQUEST: &str = "PermissionRequest";
/// The deny message when the client gave none.
const DEFAULT_DENY_MESSAGE: &str = "Rejected in Subvisor";

pub async fn handle_hook(
    sup: &Supervisor,
    p: HookReportParams,
    ctx: RequestCtx,
) -> HookReportResult {
    let Some(sup) = sup.arc() else {
        return answer(None);
    };
    // Stops a detached wait if this request is dropped (e.g. aborted after its
    // connection closed); the detached flow still cleans up after itself.
    let cancel = CancellationToken::new();
    let _stop_on_drop = cancel.clone().drop_guard();
    let flow = match p.subvisor_agent_id.clone() {
        Some(agent_id) => {
            tokio::spawn(async move { subvisor_agent_hook(sup, agent_id, p, ctx, cancel).await })
        }
        None => tokio::spawn(async move {
            terminal_hook(sup, p, ctx, cancel)
                .await
                .unwrap_or_else(|| answer(None))
        }),
    };
    flow.await.unwrap_or_else(|e| {
        eprintln!("hooks: hook handler failed: {e}");
        answer(None)
    })
}

/// Whether the hook came from a template that reports subagents and allows
/// holds (M2a's); an M1-era one passes no version.
fn tracks_subagents(p: &HookReportParams) -> bool {
    p.hooks_template.is_some_and(|v| v >= 2)
}

/// Answer at once with `output`.
fn answer(output: Option<Value>) -> HookReportResult {
    HookReportResult { output, hold: None }
}

/// Answer `hold`: the caller waits on `hook.wait`.
fn hold(hold_id: String) -> HookReportResult {
    HookReportResult {
        output: None,
        hold: Some(hold_id),
    }
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// `tool_name`, `tool_input` and (if present) `tool_use_id` of a tool hook.
fn tool_use(payload: &Value) -> Option<ToolUse> {
    Some(ToolUse {
        id: str_field(payload, "tool_use_id").map(str::to_string),
        name: str_field(payload, "tool_name")?.to_string(),
        input: payload
            .get("tool_input")
            .cloned()
            .unwrap_or_else(|| json!({})),
    })
}

/// A hook of Subvisor-run agent `agent_id` (see the module docs). Nothing for an
/// agent Subvisor does not run or that has ended.
async fn subvisor_agent_hook(
    sup: Arc<Supervisor>,
    agent_id: String,
    p: HookReportParams,
    ctx: RequestCtx,
    cancel: CancellationToken,
) -> HookReportResult {
    let live = sup.subvisor_run_live(&agent_id);
    if live {
        // Any hook, a subagent's too, keeps the session's subagents from going stale.
        sup.hook_seen(&agent_id);
    }
    if p.event == PERMISSION_REQUEST {
        return answer(subvisor_agent_permission(sup, agent_id, p, ctx, cancel).await);
    }
    if !live || !tracks_subagents(&p) {
        return answer(None);
    }
    let payload = &p.payload;
    if let Some(claude_id) = str_field(payload, "agent_id").filter(|id| subagent_id(id).is_some()) {
        match p.event.as_str() {
            "SubagentStart" => sup.subagent_start(&agent_id, payload).await,
            "SubagentStop" => sup.subagent_stop(&agent_id, payload).await,
            "PreToolUse" | "PostToolUse" => {
                if let Some(r) =
                    subagent_tool_hook(&sup, &agent_id, claude_id, &p.event, payload).await
                {
                    return r;
                }
            }
            _ => {}
        }
        return answer(None);
    }
    if p.event != "PreToolUse" {
        return answer(None);
    }
    let Some(tool) = tool_use(payload) else {
        return answer(None);
    };
    sup.record_pre_tool(&agent_id, tool.clone(), None);
    match sup
        .pre_tool_control(&agent_id, &agent_id, None, &tool)
        .await
    {
        PreTool::Hold(id) => hold(id),
        // Stop on a Subvisor-run agent kills it; no stop is ever requested here.
        PreTool::Stop => answer(Some(crate::terminal::soft_stop_output())),
        PreTool::Proceed => {
            sup.agent_call(&agent_id, None, &tool);
            answer(None)
        }
    }
}

/// A Subvisor-run agent's `PermissionRequest`. One made inside a subagent (its
/// payload's `agent_id`, else the subagent whose matching `PreToolUse` came
/// last) is that subagent's approval, and leaves the agent's state alone
/// (spec §5.3); otherwise the agent waits in `awaitingApproval`.
async fn subvisor_agent_permission(
    sup: Arc<Supervisor>,
    agent_id: String,
    p: HookReportParams,
    ctx: RequestCtx,
    cancel: CancellationToken,
) -> Option<Value> {
    let tool = tool_use(&p.payload)?;
    let (tool, matched) = sup.pre_tool_of(&agent_id, tool);
    let live = sup.live_subagents(&agent_id);
    let subagent = str_field(&p.payload, "agent_id")
        .and_then(subagent_id)
        .filter(|s| live.contains(s))
        .or_else(|| matched.filter(|s| live.contains(s)));
    let gate = match &subagent {
        Some(_) => sup.subagent_approval_gate(&agent_id)?,
        None => sup.begin_approval(&agent_id).await?,
    };
    let (target, stopping) = match gate {
        ApprovalGate::Ask(t) => (t, false),
        ApprovalGate::Stopping(t) => (t, true),
    };
    let (owner, model) = match &subagent {
        Some(sub) => (sub.clone(), sup.subagent_model(sub).or(target.model)),
        None => (agent_id.clone(), target.model),
    };
    let req = NewApproval {
        agent_id: owner.clone(),
        tool_name: tool.name,
        tool_input: tool.input,
        file_path: None,
        origin: AgentOrigin::Subvisor,
        task_id: target.task_id,
        provider: target.provider,
        model,
    };
    if stopping {
        // Recorded like any request, and denied with the stopping message.
        let registered = sup.approvals().register(req);
        sup.approvals().cancel_agent(&owner);
        let outcome = registered.wait(WaitPolicy::NoWait, cancel).await;
        return permission_output(&outcome);
    }
    // `running → awaitingApproval` (the main thread's), wait for the answer
    // (until the hook's connection closes, the agent or subagent is stopped,
    // or a client answers; not at all if nobody can answer:
    // `target.subvisor_wait`), then back. Registered before the watcher starts,
    // so an agent stopped from here on resolves it as `agentStopped`. The
    // same request reported twice (two copies of the plugin) joins the
    // first: one card, one answer for both hooks.
    let registration = sup.approvals().register_or_join(req);
    let watcher = watch(&sup, &owner, ctx.conn_closed, target.cancel, &cancel);
    let outcome = match registration {
        Registration::New(registered) => {
            Some(registered.wait(target.subvisor_wait, cancel.clone()).await)
        }
        Registration::Joined(joined) => joined.wait(cancel.clone()).await,
    };
    cancel.cancel();
    watcher.abort();
    if subagent.is_none() {
        sup.end_approval(&agent_id).await;
    }
    permission_output(&outcome?)
}

/// Fire `cancel` when the hook's connection closes or the agent is stopped.
/// A stopped agent's approvals are resolved as `agentStopped` first, so the
/// waiting hook does not see a mere disconnect.
fn watch(
    sup: &Arc<Supervisor>,
    agent_id: &str,
    conn_closed: CancellationToken,
    agent: CancellationToken,
    cancel: &CancellationToken,
) -> JoinHandle<()> {
    let sup = sup.clone();
    let agent_id = agent_id.to_string();
    let cancel = cancel.clone();
    tokio::spawn(async move {
        tokio::select! {
            () = conn_closed.cancelled() => {}
            () = agent.cancelled() => sup.approvals().cancel_agent(&agent_id),
            () = cancel.cancelled() => {}
        }
        cancel.cancel();
    })
}

/// A terminal session's hook: register the session if needed, record the
/// event, and broker a `PermissionRequest` IDE-first.
async fn terminal_hook(
    sup: Arc<Supervisor>,
    p: HookReportParams,
    ctx: RequestCtx,
    cancel: CancellationToken,
) -> Option<HookReportResult> {
    let payload = &p.payload;
    let session_id = str_field(payload, "session_id").filter(|s| valid_session_id(s))?;
    // The `SessionEnd` of a session already ended (e.g. by End session after
    // its process exited) must not register it again.
    if p.event == "SessionEnd"
        && sup
            .state(&format!("{TERMINAL_AGENT_PREFIX}{session_id}"))
            .is_some_and(|s| s.is_terminal())
    {
        return None;
    }
    let info = TerminalInfo {
        cwd: str_field(payload, "cwd").unwrap_or_default().to_string(),
        transcript_path: str_field(payload, "transcript_path").map(str::to_string),
        pid: p.claude_pid,
        model: (p.event == "SessionStart")
            .then(|| str_field(payload, "model").map(str::to_string))
            .flatten(),
        // `compact` (and `clear`) fire inside a running process, whose cwd may
        // have moved; `startup`/`resume` start one in the session's directory.
        starts_session: p.event == "SessionStart"
            && str_field(payload, "source").is_none_or(|s| s == "startup" || s == "resume"),
    };
    let agent_id = sup.terminal_session(session_id, info).await?;
    // Any hook, a subagent's too, keeps the session's subagents from going stale.
    sup.hook_seen(&agent_id);
    // An M1-era template: everything is the session's, as in M1.
    let tracked = tracks_subagents(&p);
    // A hook fired inside a subagent carries its `agent_id` (ADR-0003 #9);
    // one that is not a valid id is treated as the main thread's.
    if let Some(claude_id) =
        str_field(payload, "agent_id").filter(|id| tracked && subagent_id(id).is_some())
    {
        match p.event.as_str() {
            "SubagentStart" => {
                sup.subagent_start(&agent_id, payload).await;
                return None;
            }
            "SubagentStop" => {
                sup.subagent_stop(&agent_id, payload).await;
                return None;
            }
            "PreToolUse" | "PostToolUse" | "PermissionDenied" => {
                return subagent_tool_hook(&sup, &agent_id, claude_id, &p.event, payload).await;
            }
            _ => {}
        }
    }
    match p.event.as_str() {
        "UserPromptSubmit" => {
            let prompt = str_field(payload, "prompt").unwrap_or_default();
            let handback = crate::subagents::handback(prompt).filter(|_| tracked);
            let label = handback.as_ref().map(|h| h.agent_id.clone());
            sup.terminal_prompt(&agent_id, prompt, label).await;
            if let Some(h) = handback {
                sup.subagent_handback(&agent_id, &h).await;
            }
        }
        "PreToolUse" => {
            let tool = tool_use(payload)?;
            let stopping = sup.record_pre_tool(&agent_id, tool.clone(), None);
            sup.terminal_activity(&agent_id).await;
            let call = tool_call(&tool);
            sup.terminal_event(&agent_id, EventKind::ToolCallRequested, call.clone())
                .await;
            let control = if stopping {
                PreTool::Stop
            } else if !tracked {
                return None;
            } else {
                sup.pre_tool_control(&agent_id, &agent_id, None, &tool)
                    .await
            };
            match control {
                PreTool::Stop => {
                    sup.terminal_event(&agent_id, EventKind::ToolCallDenied, call)
                        .await;
                    return Some(answer(Some(crate::terminal::soft_stop_output())));
                }
                PreTool::Hold(id) => return Some(hold(id)),
                PreTool::Proceed => sup.agent_call(&agent_id, None, &tool),
            }
        }
        "PostToolUse" => {
            let tool = tool_use(payload)?;
            sup.terminal_tool_settled(&agent_id, &tool);
            if let Some(response) = payload.get("tool_response").filter(|_| tracked) {
                sup.agent_call_returned(&agent_id, &tool, response);
                sup.agent_call_finished(&agent_id, &tool, response).await;
            }
            sup.terminal_activity(&agent_id).await;
            let result = ToolResultPayload {
                call_id: tool.id.unwrap_or_default(),
                tool: tool.name,
                ok: true,
                output: tool_output(payload.get("tool_response")),
            };
            sup.terminal_event(&agent_id, EventKind::ToolCallCompleted, to_value(&result))
                .await;
        }
        "PermissionDenied" => {
            let tool = tool_use(payload)?;
            sup.terminal_tool_settled(&agent_id, &tool);
            if tracked {
                sup.agent_call_returned(&agent_id, &tool, &Value::Null);
            }
            sup.terminal_activity(&agent_id).await;
            sup.terminal_event(&agent_id, EventKind::ToolCallDenied, tool_call(&tool))
                .await;
        }
        PERMISSION_REQUEST => {
            let tool = tool_use(payload)?;
            return Some(answer(
                terminal_permission(sup, agent_id, tool, ctx, cancel).await,
            ));
        }
        // `stop_hook_active` needs no check: a block takes the queue it
        // delivers, so a chained `Stop` with nothing new queued gets `None`.
        "Stop" => {
            sup.forget_agent_calls(&agent_id, false);
            return Some(answer(sup.terminal_stop(&agent_id).await));
        }
        "SessionEnd" => {
            let reason = str_field(payload, "reason").unwrap_or("other");
            sup.terminal_end(&agent_id, reason).await;
        }
        _ => {}
    }
    None
}

/// A tool hook fired inside subagent `claude_id` of session `session` (a
/// terminal session or a Subvisor-run agent): logged on the subagent (registered
/// first if Subvisor never saw it start). A terminal session sees it as
/// activity (an idle one stays idle: see [`Supervisor::subagent_activity`]),
/// correlates its permission requests and soft stop with it as
/// before, and an Agent/Task call made by the subagent is pending like the
/// session's own. A stopped subagent's `PreToolUse` is denied with its own
/// instruction, a paused one's held.
async fn subagent_tool_hook(
    sup: &Supervisor,
    session: &str,
    claude_id: &str,
    event: &str,
    payload: &Value,
) -> Option<HookReportResult> {
    let tool = tool_use(payload)?;
    let sub_id = sup.subagent_seen(session, payload).await?;
    match event {
        "PreToolUse" => {
            let stopping = sup.record_pre_tool(session, tool.clone(), Some(&sub_id));
            sup.subagent_activity(session).await;
            sup.subagent_tool(session, &sub_id, EventKind::ToolCallRequested, &tool, None)
                .await;
            let output = match sup
                .pre_tool_control(&sub_id, session, Some(claude_id), &tool)
                .await
            {
                PreTool::Hold(id) => return Some(hold(id)),
                PreTool::Stop => Some(crate::terminal::subagent_stop_output()),
                PreTool::Proceed if stopping => Some(crate::terminal::soft_stop_output()),
                PreTool::Proceed => None,
            };
            if output.is_some() {
                sup.subagent_tool(session, &sub_id, EventKind::ToolCallDenied, &tool, None)
                    .await;
                return Some(answer(output));
            }
            sup.agent_call(session, Some(claude_id), &tool);
        }
        "PostToolUse" => {
            sup.terminal_tool_settled(session, &tool);
            let response = payload.get("tool_response");
            if let Some(response) = response {
                sup.agent_call_returned(session, &tool, response);
                sup.agent_call_finished(session, &tool, response).await;
            }
            sup.subagent_activity(session).await;
            sup.subagent_tool(
                session,
                &sub_id,
                EventKind::ToolCallCompleted,
                &tool,
                response,
            )
            .await;
        }
        _ => {
            sup.terminal_tool_settled(session, &tool);
            sup.agent_call_returned(session, &tool, &Value::Null);
            sup.subagent_activity(session).await;
            sup.subagent_tool(session, &sub_id, EventKind::ToolCallDenied, &tool, None)
                .await;
        }
    }
    None
}

/// Ask the IDE (see [`Supervisor::terminal_wait_policy`]) while the terminal
/// prompt is also open. Only an IDE answer, or a subagent's Stop (a deny),
/// produces output; on timeout, an answer in the terminal or a dropped
/// connection the hook returns nothing and Claude Code's own prompt decides.
/// A request about a subagent's call is that subagent's approval: the
/// session's state does not change.
async fn terminal_permission(
    sup: Arc<Supervisor>,
    agent_id: String,
    tool: ToolUse,
    ctx: RequestCtx,
    cancel: CancellationToken,
) -> Option<Value> {
    let (tool, subagent) = sup.pre_tool_of(&agent_id, tool);
    if subagent.is_some() {
        sup.subagent_activity(&agent_id).await;
    } else {
        sup.terminal_activity(&agent_id).await;
    }
    let wait = sup.terminal_wait_policy().await;
    let target = match &subagent {
        Some(_) => sup.terminal_approval_target(&agent_id)?,
        None => {
            let ApprovalGate::Ask(target) = sup.begin_approval(&agent_id).await? else {
                // Only Subvisor-run agents finish; nothing to pair with `end_approval`.
                return None;
            };
            target
        }
    };
    let main_thread = subagent.is_none();
    let (owner, model) = match subagent {
        Some(sub) => {
            let model = sup.subagent_model(&sub).or(target.model);
            (sub, model)
        }
        None => (agent_id.clone(), target.model),
    };
    let req = NewApproval {
        agent_id: owner.clone(),
        tool_name: tool.name.clone(),
        tool_input: tool.input.clone(),
        file_path: None,
        origin: AgentOrigin::Terminal,
        task_id: target.task_id,
        provider: target.provider,
        model,
    };
    let Some(registered) = sup.terminal_register_approval(&agent_id, req, tool) else {
        if main_thread {
            sup.end_approval(&agent_id).await;
        }
        return None;
    };
    let approval_id = registered.id().to_string();
    let watcher = watch(&sup, &owner, ctx.conn_closed, target.cancel, &cancel);
    let outcome = registered.wait(wait, cancel.clone()).await;
    cancel.cancel();
    watcher.abort();
    sup.terminal_approval_done(&agent_id, &approval_id);
    if main_thread {
        sup.end_approval(&agent_id).await;
    }
    // A stopped subagent's request is denied with the stop instruction
    // (`deny_agent`); a stopped session's has no decision.
    if matches!(
        outcome.by,
        ApprovalResolver::Client | ApprovalResolver::AgentStopped
    ) {
        permission_output(&outcome)
    } else {
        None
    }
}

pub(crate) fn tool_call(tool: &ToolUse) -> Value {
    to_value(&ToolCallPayload {
        call_id: tool.id.clone().unwrap_or_default(),
        tool: tool.name.clone(),
        args: tool.input.clone(),
        risk: risk_for(&tool.name),
    })
}

/// `tool_response` as text (JSON unless it is a string), redacted before it
/// is cut to 2048 chars so no secret is split past the redactor.
pub(crate) fn tool_output(response: Option<&Value>) -> String {
    let mut v = response.cloned().unwrap_or(Value::Null);
    crate::redact::redact(&mut v);
    let text = match v {
        Value::Null => String::new(),
        Value::String(s) => s,
        other => other.to_string(),
    };
    truncate(&text)
}

fn to_value<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// The `PermissionRequest` hook output for `outcome` (ADR-0003 finding 2).
/// No decision means no output: Claude Code then behaves as without Subvisor
/// (for Subvisor-run agents under `--permission-prompts none`, that is a denial).
fn permission_output(outcome: &ApprovalOutcome) -> Option<Value> {
    let decision = match outcome.decision {
        ApprovalDecision::Allow => json!({"behavior": "allow"}),
        ApprovalDecision::Deny => {
            let message = outcome
                .message
                .as_deref()
                .filter(|m| !m.is_empty())
                .unwrap_or(DEFAULT_DENY_MESSAGE);
            json!({"behavior": "deny", "message": message})
        }
        ApprovalDecision::None => return None,
    };
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": PERMISSION_REQUEST,
            "decision": decision,
        }
    }))
}
