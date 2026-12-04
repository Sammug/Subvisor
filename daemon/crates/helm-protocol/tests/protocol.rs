use helm_protocol::{Event, protocol_dir, render, schemas};

/// Fails when the committed schemas differ from the Rust types (schema drift).
#[test]
fn committed_schemas_match_rust_types() {
    let dir = protocol_dir().join("schemas");
    for (name, schema) in schemas() {
        let path = dir.join(format!("{name}.schema.json"));
        let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
        assert_eq!(
            on_disk,
            render(&schema).unwrap(),
            "{} is stale — run `cargo run -p helm-protocol --bin export-schema`",
            path.display()
        );
    }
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
        count += 1;
    }
    assert!(count > 0, "no event fixtures found in {}", dir.display());
}

mod rpc_types {
    use helm_protocol::rpc::{RequestId, RpcError, RpcRequest, RpcResponse};
    use helm_protocol::{AgentState, DispatchParams};
    use serde_json::{Value, json};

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
        let p: helm_protocol::HelloParams =
            serde_json::from_str(r#"{"client":"c","protocol":1}"#).unwrap();
        assert!(!p.approvals);
    }

    #[test]
    fn new_event_kind_wire_names() {
        use helm_protocol::EventKind::*;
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
    fn error_codes_and_methods() {
        use helm_protocol::rpc::{codes, methods};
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
    use helm_protocol::rpc::AgentsListResult;
    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(protocol_dir().join("fixtures/agents.list.result.json")).unwrap(),
    )
    .unwrap();
    let v: AgentsListResult = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(serde_json::to_value(&v).unwrap(), raw);
}

#[test]
fn approval_requested_payload_fixture_round_trips() {
    use helm_protocol::ApprovalRequestedPayload;
    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(protocol_dir().join("fixtures/payload.approval.requested.json"))
            .unwrap(),
    )
    .unwrap();
    let v: ApprovalRequestedPayload = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(serde_json::to_value(&v).unwrap(), raw);
}
