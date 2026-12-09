use subvisor_protocol::{Event, SCHEMA_FILE, protocol_dir, render, schema};

/// Fails when the committed schema differs from the Rust types (schema drift).
#[test]
fn committed_schemas_match_rust_types() {
    let dir = protocol_dir().join("schemas");
    let path = dir.join(SCHEMA_FILE);
    let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(
        on_disk,
        render(&schema()).unwrap(),
        "{} is stale — run `cargo run -p subvisor-protocol --bin export-schema`",
        path.display()
    );
    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".schema.json"))
        .collect();
    files.sort();
    assert_eq!(
        files,
        [SCHEMA_FILE],
        "stale schema files — run `cargo run -p subvisor-protocol --bin export-schema`"
    );
}

/// Every type is a named `$defs` entry, and no definition is inlined into
/// another (that would make the code generators emit structural copies).
#[test]
fn bundle_defines_each_type_once_by_rust_name() {
    let schema = schema();
    let defs = schema.get("$defs").and_then(|d| d.as_object()).unwrap();
    for name in [
        "Event",
        "AgentSummary",
        "AgentsListResult",
        "Usage",
        "DispatchParams",
        "DispatchContext",
        "Selection",
        "Diagnostic",
        "Approval",
        "ApprovalsListResult",
        "ApprovalRequestedPayload",
        "RpcResponse",
        "RpcError",
    ] {
        assert!(defs.contains_key(name), "missing $defs/{name}");
    }
    // Nested types are references, not copies.
    assert_eq!(
        defs["AgentsListResult"]["properties"]["agents"]["items"]["$ref"],
        "#/$defs/AgentSummary"
    );
    assert_eq!(
        defs["DispatchContext"]["properties"]["selection"]["anyOf"][0]["$ref"],
        "#/$defs/Selection"
    );
    let rendered = render(&schema).unwrap();
    assert_eq!(
        rendered.matches("\"$defs\"").count(),
        1,
        "nested $defs found"
    );
}

/// Golden fixtures must round-trip losslessly.
#[test]
fn event_fixtures_round_trip() {
    let dir = protocol_dir().join("fixtures");
    let mut count = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.starts_with("event.") || !name.ends_with(".json") {
            continue;
        }
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let event: Event =
            serde_json::from_value(raw.clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            raw,
            "{name} did not round-trip"
        );
        payload_round_trips(&name, event.kind, &event.payload);
        count += 1;
    }
    assert!(count > 0, "no event fixtures found in {}", dir.display());
}

/// Decodes an event payload into its typed struct (per `kind`) and checks it
/// re-encodes losslessly. A kind without a typed payload fails, so every event
/// fixture exercises the payload type clients decode.
fn payload_round_trips(
    name: &str,
    kind: subvisor_protocol::EventKind,
    payload: &serde_json::Value,
) {
    use serde::Serialize;
    use serde::de::DeserializeOwned;
    use subvisor_protocol::EventKind as K;
    use subvisor_protocol::payloads::*;

    fn check<T: DeserializeOwned + Serialize>(name: &str, payload: &serde_json::Value) {
        let typed: T = serde_json::from_value(payload.clone())
            .unwrap_or_else(|e| panic!("{name}: payload does not decode: {e}"));
        assert_eq!(
            &serde_json::to_value(&typed).unwrap(),
            payload,
            "{name}: payload did not round-trip"
        );
    }

    match kind {
        K::SessionStarted => check::<SessionStartedPayload>(name, payload),
        K::MessageDelta | K::ReasoningDelta => check::<TextDeltaPayload>(name, payload),
        K::ToolCallRequested => check::<ToolCallPayload>(name, payload),
        K::ToolCallCompleted => check::<ToolResultPayload>(name, payload),
        K::State => check::<StatePayload>(name, payload),
        K::Error => check::<ErrorPayload>(name, payload),
        K::ApprovalRequested => check::<ApprovalRequestedPayload>(name, payload),
        K::ApprovalResolved => check::<ApprovalResolvedPayload>(name, payload),
        K::MessageUser | K::MessageInjected => check::<MessagePayload>(name, payload),
        K::TurnCompleted => check::<TurnCompletedPayload>(name, payload),
        K::SessionEnded => check::<SessionEndedPayload>(name, payload),
        other => panic!("{name}: no typed payload mapped for {other:?}"),
    }
}

mod rpc_types {
    use serde_json::{Value, json};
    use subvisor_protocol::rpc::{RequestId, RpcError, RpcRequest, RpcResponse};
    use subvisor_protocol::{AgentState, DispatchParams};

    #[test]
    fn dispatch_params_defaults_provider_to_claude_code() {
        let p: DispatchParams = serde_json::from_str(r#"{"prompt":"p","cwd":"/r"}"#).unwrap();
        assert_eq!(p.provider, "claude-code");
        assert_eq!(p.model, None);
    }

    #[test]
    fn rpc_response_ok_omits_error() {
        let v = serde_json::to_value(RpcResponse::ok(RequestId::Num(1), json!({}))).unwrap();
        assert_eq!(v, json!({"jsonrpc":"2.0","id":1,"result":{}}));
    }

    #[test]
    fn rpc_response_err_with_unknown_id_is_null() {
        let err = RpcError {
            code: -32700,
            message: "parse error".into(),
            data: None,
        };
        let v = serde_json::to_value(RpcResponse::err(None, err)).unwrap();
        assert_eq!(v["id"], Value::Null);
        assert!(v.get("id").is_some());
        assert!(v.get("result").is_none());
        assert_eq!(v["error"]["code"], -32700);
    }

    #[test]
    fn rpc_request_accepts_string_id() {
        let r: RpcRequest =
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":"a","method":"m"}"#).unwrap();
        assert_eq!(r.id, RequestId::Str("a".into()));
        assert_eq!(r.params, Value::Null);
    }

    #[test]
    fn terminal_states() {
        use AgentState::*;
        for s in [Completed, Failed, Killed, Ended] {
            assert!(s.is_terminal(), "{s:?}");
        }
        for s in [Created, Running, AwaitingApproval, Paused, Idle] {
            assert!(!s.is_terminal(), "{s:?}");
        }
    }

    #[test]
    fn agent_state_wire_names() {
        assert_eq!(
            serde_json::to_string(&AgentState::Idle).unwrap(),
            "\"idle\""
        );
        assert_eq!(
            serde_json::to_string(&AgentState::Ended).unwrap(),
            "\"ended\""
        );
    }

    #[test]
    fn dispatch_params_defaults() {
        let p: DispatchParams = serde_json::from_str(r#"{"prompt":"p","cwd":"/x"}"#).unwrap();
        assert!(!p.worktree);
        assert!(!p.finish_after_first_result);
        assert_eq!(p.context, None);
        assert_eq!(p.resume_session_id, None);
    }

    #[test]
    fn hello_params_approvals_default_false() {
        let p: subvisor_protocol::HelloParams =
            serde_json::from_str(r#"{"client":"c","protocol":1}"#).unwrap();
        assert!(!p.approvals);
    }

    #[test]
    fn new_event_kind_wire_names() {
        use subvisor_protocol::EventKind::*;
        for (k, n) in [
            (ApprovalRequested, "approval.requested"),
            (ApprovalResolved, "approval.resolved"),
            (MessageUser, "message.user"),
            (MessageInjected, "message.injected"),
            (TurnCompleted, "turn.completed"),
            (SessionEnded, "session.ended"),
        ] {
            assert_eq!(serde_json::to_value(k).unwrap(), json!(n));
        }
    }

    #[test]
    fn event_kind_names() {
        use subvisor_protocol::EventKind::*;
        for (k, n) in [
            (SubagentStarted, "subagent.started"),
            (SubagentResult, "subagent.result"),
            (PauseRequested, "pause.requested"),
            (PauseReleased, "pause.released"),
        ] {
            assert_eq!(serde_json::to_value(k).unwrap(), json!(n));
        }
    }

    #[test]
    fn agent_summary_old_json_parses() {
        let old = json!({
            "agentId": "a1", "origin": "subvisor", "state": "running", "title": "t",
            "cwd": "/w", "hasPid": true, "pendingApprovals": 0, "queuedMessages": 0,
            "lastActivity": "2026-01-01T00:00:00Z"
        });
        let s: subvisor_protocol::AgentSummary = serde_json::from_value(old).unwrap();
        assert_eq!(s.kind, subvisor_protocol::AgentKind::Session);
        assert_eq!(s.tool_calls, 0);
        assert_eq!(s.parent_agent_id, None);
        assert!(!s.background && !s.pausing && !s.result_available);
        assert_eq!(s.running_subagents, 0);
    }

    #[test]
    fn hook_report_result_hold_omitted_when_none() {
        let r = subvisor_protocol::HookReportResult {
            output: None,
            hold: None,
        };
        assert_eq!(serde_json::to_value(&r).unwrap(), json!({}));
    }

    #[test]
    fn subagent_codes_methods_and_payloads() {
        use subvisor_protocol::rpc::{codes, methods};
        assert_eq!(codes::NOT_SUPPORTED_FOR_KIND, -32016);
        assert_eq!(codes::NO_RESULT, -32017);
        assert_eq!(methods::AGENT_PAUSE, "agent.pause");
        assert_eq!(methods::AGENT_RESUME, "agent.resume");
        assert_eq!(methods::AGENT_RESULT, "agent.result");
        assert_eq!(methods::SESSIONS_UNCONNECTED, "sessions.unconnected");
        assert_eq!(methods::HOOK_WAIT, "hook.wait");
        let m = subvisor_protocol::MessagePayload {
            text: "x".into(),
            handback: None,
        };
        assert_eq!(serde_json::to_value(&m).unwrap(), json!({"text": "x"}));
    }

    #[test]
    fn error_codes_and_methods() {
        use subvisor_protocol::rpc::{codes, methods};
        assert_eq!(codes::APPROVAL_NOT_FOUND, -32007);
        assert_eq!(codes::NOT_A_REPO, -32013);
        assert_eq!(codes::PROCESS_DID_NOT_EXIT, -32014);
        assert_eq!(codes::INBOX_FULL, -32015);
        assert_eq!(methods::AGENT_TAKE_OVER, "agent.takeOver");
        assert_eq!(methods::HOOK_REPORT, "hook.report");
    }
}

/// Golden fixtures for non-event payloads and results.
#[test]
fn agents_list_result_fixture_round_trips() {
    use subvisor_protocol::rpc::AgentsListResult;
    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(protocol_dir().join("fixtures/agents.list.result.json")).unwrap(),
    )
    .unwrap();
    let v: AgentsListResult = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(serde_json::to_value(&v).unwrap(), raw);
}

#[test]
fn approval_requested_payload_fixture_round_trips() {
    use subvisor_protocol::ApprovalRequestedPayload;
    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(protocol_dir().join("fixtures/payload.approval.requested.json"))
            .unwrap(),
    )
    .unwrap();
    let v: ApprovalRequestedPayload = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(serde_json::to_value(&v).unwrap(), raw);
}
