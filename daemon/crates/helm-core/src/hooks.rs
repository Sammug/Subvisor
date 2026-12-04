//! `hook.report`: Claude Code hook events relayed by `helm hook`.
//!
//! Helm-run agents (`helmAgentId` set) only need the hook for approvals: their
//! stream-json output already carries everything else. Terminal sessions
//! (`helmAgentId` absent) are registered and driven from their hooks.

use std::sync::Arc;

use helm_protocol::rpc::{HookReportParams, HookReportResult};
use helm_protocol::{AgentOrigin, ApprovalDecision};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::RequestCtx;
use crate::approvals::{ApprovalOutcome, NewApproval, WaitPolicy};
use crate::supervisor::Supervisor;

const PERMISSION_REQUEST: &str = "PermissionRequest";
/// The deny message when the client gave none.
const DEFAULT_DENY_MESSAGE: &str = "Rejected in Helm";

pub async fn handle_hook(
    sup: &Supervisor,
    p: HookReportParams,
    ctx: RequestCtx,
) -> HookReportResult {
    let output = match p.helm_agent_id.clone() {
        Some(agent_id) => helm_agent_hook(sup, &agent_id, p, ctx).await,
        None => terminal_hook(sup, p, ctx).await,
    };
    HookReportResult { output }
}

/// Terminal sessions: not handled yet, so Claude Code proceeds as if Helm
/// were absent.
async fn terminal_hook(_sup: &Supervisor, _p: HookReportParams, _ctx: RequestCtx) -> Option<Value> {
    None
}

async fn helm_agent_hook(
    sup: &Supervisor,
    agent_id: &str,
    p: HookReportParams,
    ctx: RequestCtx,
) -> Option<Value> {
    if p.event != PERMISSION_REQUEST {
        return None;
    }
    let tool_name = p.payload.get("tool_name")?.as_str()?.to_string();
    let tool_input = p
        .payload
        .get("tool_input")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let sup = sup.arc()?;
    // Stops the wait if this request is dropped (e.g. aborted after its
    // connection closed); the detached flow still restores the agent's state.
    let cancel = CancellationToken::new();
    let _stop_on_drop = cancel.clone().drop_guard();
    let flow = tokio::spawn(permission_flow(
        sup,
        agent_id.to_string(),
        tool_name,
        tool_input,
        ctx.conn_closed,
        cancel,
    ));
    flow.await.ok().flatten()
}

/// `running → awaitingApproval`, wait for the answer (until the hook's
/// connection closes, the agent is stopped, or a client answers), then back.
async fn permission_flow(
    sup: Arc<Supervisor>,
    agent_id: String,
    tool_name: String,
    tool_input: Value,
    conn_closed: CancellationToken,
    cancel: CancellationToken,
) -> Option<Value> {
    let target = sup.begin_approval(&agent_id).await?;
    let watcher = tokio::spawn({
        let cancel = cancel.clone();
        let agent = target.cancel.clone();
        async move {
            tokio::select! {
                () = conn_closed.cancelled() => {}
                () = agent.cancelled() => {}
                () = cancel.cancelled() => {}
            }
            cancel.cancel();
        }
    });
    let req = NewApproval {
        agent_id: agent_id.clone(),
        tool_name,
        tool_input,
        file_path: None,
        origin: AgentOrigin::Helm,
        task_id: Some(target.task_id),
        provider: target.provider,
        model: target.model,
    };
    let outcome = sup
        .approvals()
        .request(req, WaitPolicy::UntilAnswered, cancel.clone())
        .await;
    cancel.cancel();
    watcher.abort();
    sup.end_approval(&agent_id).await;
    permission_output(&outcome)
}

/// The `PermissionRequest` hook output for `outcome` (ADR-0003 finding 2).
/// No decision means no output: Claude Code then behaves as without Helm
/// (for Helm-run agents under `--permission-prompts none`, that is a denial).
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
