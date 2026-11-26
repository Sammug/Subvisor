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
        for s in [Completed, Failed, Killed] {
            assert!(s.is_terminal(), "{s:?}");
        }
        for s in [Created, Running, AwaitingApproval, Paused] {
            assert!(!s.is_terminal(), "{s:?}");
        }
    }
}
