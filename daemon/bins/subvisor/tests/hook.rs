//! `subvisor hook` must never block Claude Code: every failure exits 0 with empty stdout.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use subvisor_protocol::DaemonInfo;

// Wall-clock bounds are 1 s (not 500 ms): they flaked under full-workspace build load.
const PAYLOAD: &str = r#"{"hook_event_name":"X","session_id":"s"}"#;

/// Runs `subvisor hook <event>` with a temp `SUBVISOR_HOME` and returns the output and elapsed time.
fn run_hook(home: &Path, event: &str, stdin: &[u8]) -> (Output, Duration) {
    run_hook_as(home, event, stdin, None)
}

/// [`run_hook`] with `SUBVISOR_AGENT_ID` set (a Subvisor-run agent's hook) if `agent` is given.
fn run_hook_as(home: &Path, event: &str, stdin: &[u8], agent: Option<&str>) -> (Output, Duration) {
    let started = Instant::now();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_subvisor"));
    cmd.args(["hook", event]).env("SUBVISOR_HOME", home);
    match agent {
        Some(a) => cmd.env("SUBVISOR_AGENT_ID", a),
        None => cmd.env_remove("SUBVISOR_AGENT_ID"),
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut sin = child.stdin.take().unwrap();
    let data = stdin.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = sin.write_all(&data);
    });
    let out = child.wait_with_output().unwrap();
    let _ = writer.join();
    (out, started.elapsed())
}

fn assert_open(out: &Output) {
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty(), "stdout: {:?}", out.stdout);
    assert!(out.stderr.is_empty(), "stderr: {:?}", out.stderr);
}

fn unused_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn write_info(home: &Path, port: u16, token: &str) {
    subvisor_client::discovery::write(
        home,
        &DaemonInfo {
            port,
            token: token.into(),
            pid: std::process::id(),
            version: "0".into(),
        },
    )
    .unwrap();
}

#[test]
fn hook_fails_open_no_daemon() {
    let home = tempfile::tempdir().unwrap();
    let (out, dt) = run_hook(home.path(), "PermissionRequest", PAYLOAD.as_bytes());
    assert_open(&out);
    assert!(dt < Duration::from_secs(1), "took {dt:?}");
}

#[test]
fn hook_fails_open_dead_port() {
    let home = tempfile::tempdir().unwrap();
    write_info(home.path(), unused_port(), "tok");
    let (out, dt) = run_hook(home.path(), "PermissionRequest", PAYLOAD.as_bytes());
    assert_open(&out);
    assert!(dt < Duration::from_secs(1), "took {dt:?}");
}

#[test]
fn hook_fails_open_bad_token() {
    // A listener that answers every connection with 401, like the daemon does for a bad token.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let mut s = s;
            let _ = s.write_all(
                b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            );
        }
    });
    let home = tempfile::tempdir().unwrap();
    write_info(home.path(), port, "wrong");
    let (out, dt) = run_hook(home.path(), "PermissionRequest", PAYLOAD.as_bytes());
    assert_open(&out);
    assert!(dt < Duration::from_secs(1), "took {dt:?}");
}

#[test]
fn hook_fails_open_hung_daemon_non_blocking_event() {
    // Accepts and never responds: the connect (300 ms) or response (2 s) timeout fires.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for s in l.incoming().flatten() {
            held.push(s);
        }
    });
    let home = tempfile::tempdir().unwrap();
    write_info(home.path(), port, "tok");
    let (out, dt) = run_hook(home.path(), "PostToolUse", PAYLOAD.as_bytes());
    assert_open(&out);
    assert!(dt < Duration::from_millis(2500), "took {dt:?}");
}

/// A Subvisor-run agent's stream carries its main thread, so only approvals,
/// subagent tracking and holds reach the daemon: `PermissionRequest`,
/// `PreToolUse`, `SubagentStart`, `SubagentStop`, and `PostToolUse` from a
/// subagent. Every other event exits at once, without touching the daemon.
#[test]
fn hook_subvisor_agent_forwards_only_subagent_and_control_events() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // Counts connections; holds them open without answering.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    {
        let accepted = accepted.clone();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for s in l.incoming().flatten() {
                accepted.fetch_add(1, Ordering::SeqCst);
                held.push(s);
            }
        });
    }
    let home = tempfile::tempdir().unwrap();
    write_info(home.path(), port, "tok");
    for event in [
        "PostToolUse",
        "Stop",
        "SessionStart",
        "SessionEnd",
        "UserPromptSubmit",
    ] {
        let (out, dt) = run_hook_as(home.path(), event, PAYLOAD.as_bytes(), Some("ag_1"));
        assert_open(&out);
        assert!(dt < Duration::from_secs(1), "{event} took {dt:?}");
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(accepted.load(Ordering::SeqCst), 0, "a hook connected");
    // These go to the daemon (here: one that never answers the handshake, so
    // the 300 ms connect timeout fails them open).
    let from_subagent = r#"{"hook_event_name":"PostToolUse","session_id":"s","agent_id":"a1"}"#;
    let forwarded = [
        ("PermissionRequest", PAYLOAD),
        ("PreToolUse", PAYLOAD),
        ("SubagentStart", PAYLOAD),
        ("SubagentStop", PAYLOAD),
        ("PostToolUse", from_subagent),
    ];
    for (n, (event, payload)) in forwarded.into_iter().enumerate() {
        let (out, _) = run_hook_as(home.path(), event, payload.as_bytes(), Some("ag_1"));
        assert_open(&out);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(accepted.load(Ordering::SeqCst), n + 1, "{event}");
    }
}

#[test]
fn hook_fails_open_garbage_stdin_and_oversize() {
    let home = tempfile::tempdir().unwrap();
    let (out, _) = run_hook(home.path(), "PostToolUse", b"not json");
    assert_open(&out);
    let big = vec![b'a'; 4 * 1024 * 1024 + 10];
    let (out, _) = run_hook(home.path(), "PostToolUse", &big);
    assert_open(&out);
}

#[test]
fn materialize_plugin_substitutes_path() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = dir.path().join("claude-plugin");
    let bin = dir.path().join("my $HOME `x` 'q' subvisor");
    std::fs::write(&bin, b"").unwrap();
    subvisor_client::materialize_plugin(&plugin, &bin).unwrap();
    // Idempotent.
    subvisor_client::materialize_plugin(&plugin, &bin).unwrap();

    let abs = bin.canonicalize().unwrap();
    let hooks: serde_json::Value =
        serde_json::from_slice(&std::fs::read(plugin.join("hooks/hooks.json")).unwrap()).unwrap();
    let hooks = hooks["hooks"].as_object().unwrap();
    assert_eq!(hooks.len(), 10);
    for ev in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PermissionRequest",
        "PermissionDenied",
        "Stop",
        "SubagentStart",
        "SubagentStop",
        "SessionEnd",
    ] {
        let h = &hooks[ev][0]["hooks"][0];
        assert_eq!(h["type"], "command");
        assert_eq!(
            h["command"],
            format!(
                "'{}' hook {ev} --template {}",
                abs.display().to_string().replace('\'', "'\\''"),
                subvisor_protocol::HOOKS_TEMPLATE_VERSION
            ),
            "{ev}"
        );
        let want = if matches!(ev, "PermissionRequest" | "PreToolUse") {
            3600
        } else {
            10
        };
        assert_eq!(h["timeout"], want, "{ev}");
    }
    let pj: serde_json::Value =
        serde_json::from_slice(&std::fs::read(plugin.join(".claude-plugin/plugin.json")).unwrap())
            .unwrap();
    assert_eq!(pj["name"], "subvisor");
    assert_eq!(pj["version"], env!("CARGO_PKG_VERSION"));
    let mj: serde_json::Value = serde_json::from_slice(
        &std::fs::read(plugin.join(".claude-plugin/marketplace.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(mj["name"], "subvisor-local");
    assert_eq!(mj["plugins"][0]["name"], "subvisor");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&plugin), 0o700);
        assert_eq!(mode(&plugin.join("hooks")), 0o700);
        assert_eq!(mode(&plugin.join("hooks/hooks.json")), 0o600);
        assert_eq!(mode(&plugin.join(".claude-plugin/plugin.json")), 0o600);
    }
}

#[test]
fn hook_fails_open_hung_after_hello_uses_response_timeout() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.set_nonblocking(true).unwrap();
    let port = l.local_addr().unwrap().port();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.spawn(async move {
        let l = tokio::net::TcpListener::from_std(l).unwrap();
        loop {
            let (s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
                while let Some(Ok(Message::Text(t))) = ws.next().await {
                    let v: serde_json::Value = serde_json::from_str(t.as_str()).unwrap();
                    if v["method"] == "session.hello" {
                        let r = serde_json::json!({"jsonrpc": "2.0", "id": v["id"],
                            "result": {"protocol": 1, "daemonVersion": "0", "serverVersion": "0"}});
                        let _ = ws.send(Message::text(r.to_string())).await;
                    }
                    // hook.report: never answered.
                }
            });
        }
    });
    let home = tempfile::tempdir().unwrap();
    write_info(home.path(), port, "tok");
    let (out, dt) = run_hook(home.path(), "PostToolUse", PAYLOAD.as_bytes());
    assert_open(&out);
    assert!(dt > Duration::from_millis(1500), "returned early: {dt:?}");
    // 2 s response timeout plus process start; 2.5 s flaked under workspace load.
    assert!(dt < Duration::from_millis(3000), "took {dt:?}");
}

/// Claude Code may close the pipe before Subvisor answers; that must not panic or change the exit code.
#[cfg(unix)]
#[test]
fn hook_closed_stdout_still_exits_zero_silently() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.set_nonblocking(true).unwrap();
    let port = l.local_addr().unwrap().port();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.spawn(async move {
        let l = tokio::net::TcpListener::from_std(l).unwrap();
        loop {
            let (s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
                while let Some(Ok(Message::Text(t))) = ws.next().await {
                    let v: serde_json::Value = serde_json::from_str(t.as_str()).unwrap();
                    let result = if v["method"] == "session.hello" {
                        serde_json::json!({"protocol": 1, "daemonVersion": "0", "serverVersion": "0"})
                    } else {
                        serde_json::json!({"output": {"x": 1}})
                    };
                    let r = serde_json::json!({"jsonrpc": "2.0", "id": v["id"], "result": result});
                    let _ = ws.send(Message::text(r.to_string())).await;
                }
            });
        }
    });
    let home = tempfile::tempdir().unwrap();
    write_info(home.path(), port, "tok");
    let mut child = Command::new(env!("CARGO_BIN_EXE_subvisor"))
        .args(["hook", "PostToolUse"])
        .env("SUBVISOR_HOME", home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take()); // read end closed: writing gets EPIPE
    child
        .stdin
        .take()
        .unwrap()
        .write_all(PAYLOAD.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stderr.is_empty(), "stderr: {:?}", out.stderr);
}

#[test]
fn hook_missing_event_arg_exits_zero() {
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_subvisor"))
        .arg("hook")
        .env("SUBVISOR_HOME", home.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_open(&out);
}
