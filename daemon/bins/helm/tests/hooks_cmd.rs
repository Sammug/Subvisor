//! `helm hooks install|uninstall|status` against a fake `claude` that records its argv.

use std::path::PathBuf;
use std::process::{Command, Output};

fn fake() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude-hooks.sh")
}

struct Env {
    home: tempfile::TempDir,
    log: PathBuf,
}

impl Env {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let log = home.path().join("argv.log");
        Env { home, log }
    }

    fn helm(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_helm"));
        c.args(args)
            .arg("--claude-bin")
            .arg(fake())
            .env("HELM_HOME", self.home.path())
            .env("FAKE_CLAUDE_LOG", &self.log)
            .env(
                "HELM_MANAGED_SETTINGS_PATH",
                self.home.path().join("no-such-managed.json"),
            );
        for (k, v) in extra {
            c.env(k, v);
        }
        c.output().unwrap()
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn plugin_dir(&self) -> PathBuf {
        self.home.path().join("claude-plugin")
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn install_runs_marketplace_add_then_install() {
    let e = Env::new();
    let out = e.helm(&["hooks", "install"], &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let dir = e.plugin_dir();
    assert_eq!(
        e.calls(),
        vec![
            format!("plugin marketplace add {}", dir.display()),
            "plugin install helm@helm-local".to_string(),
        ]
    );
    assert!(dir.join("hooks/hooks.json").exists());
    assert!(stdout(&out).contains(
        "Helm hooks installed. New Claude Code sessions will report to Helm; \
         restart running sessions to include them."
    ));
}

#[test]
fn install_tolerates_already_added_marketplace() {
    let e = Env::new();
    let out = e.helm(
        &["hooks", "install"],
        &[
            ("FAKE_CLAUDE_FAIL_ON", "marketplace add"),
            (
                "FAKE_CLAUDE_FAIL_MSG",
                "Marketplace 'helm-local' is already added",
            ),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(e.calls().len(), 2);
}

#[test]
fn install_failure_prints_manual_commands() {
    let e = Env::new();
    let out = e.helm(
        &["hooks", "install"],
        &[("FAKE_CLAUDE_FAIL_ON", "plugin install")],
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    let dir = e.plugin_dir();
    assert!(
        err.contains(&format!("claude plugin marketplace add {}", dir.display())),
        "{err}"
    );
    assert!(
        err.contains("claude plugin install helm@helm-local"),
        "{err}"
    );
    assert!(!stdout(&out).contains("Helm hooks installed"));
}

#[test]
fn uninstall_runs_uninstall_then_marketplace_remove() {
    let e = Env::new();
    let out = e.helm(&["hooks", "uninstall"], &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        e.calls(),
        vec![
            "plugin uninstall helm@helm-local",
            "plugin marketplace remove helm-local"
        ]
    );
}

fn materialize(e: &Env) {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_helm"));
    helm_client::materialize_plugin(&e.plugin_dir(), &bin).unwrap();
}

#[test]
fn status_json_shape() {
    let e = Env::new();
    materialize(&e);
    let out = e.helm(
        &["hooks", "status", "--json"],
        &[("FAKE_CLAUDE_LIST", "helm@helm-local  1.0  enabled")],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v: serde_json::Value = serde_json::from_str(stdout(&out).trim()).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"installed": true, "helmPathOk": true, "blockedByPolicy": null})
    );

    // Not installed, and the helm path in hooks.json is gone.
    let e2 = Env::new();
    let bad = e2.plugin_dir();
    materialize(&e2);
    let p = bad.join("hooks/hooks.json");
    let s = std::fs::read_to_string(&p).unwrap();
    let helm = std::fs::canonicalize(env!("CARGO_BIN_EXE_helm")).unwrap();
    std::fs::write(&p, s.replace(helm.to_str().unwrap(), "/nonexistent/helm")).unwrap();
    let out = e2.helm(
        &["hooks", "status", "--json"],
        &[("FAKE_CLAUDE_LIST", "other@x")],
    );
    let v: serde_json::Value = serde_json::from_str(stdout(&out).trim()).unwrap();
    assert_eq!(v["installed"], false);
    assert_eq!(v["helmPathOk"], false);
}

#[test]
fn status_detects_policy_block() {
    let e = Env::new();
    materialize(&e);
    let managed = e.home.path().join("managed.json");
    let status = |content: &str| {
        std::fs::write(&managed, content).unwrap();
        let out = e.helm(
            &["hooks", "status", "--json"],
            &[
                ("HELM_MANAGED_SETTINGS_PATH", managed.to_str().unwrap()),
                ("FAKE_CLAUDE_LIST", "helm@helm-local"),
            ],
        );
        let v: serde_json::Value = serde_json::from_str(stdout(&out).trim()).unwrap();
        v["blockedByPolicy"].clone()
    };
    assert_eq!(status(r#"{"disableAllHooks": true}"#), "disableAllHooks");
    assert_eq!(
        status(r#"{"allowManagedHooksOnly": true}"#),
        "allowManagedHooksOnly"
    );
    assert_eq!(
        status(r#"{"strictPluginOnlyCustomization": true}"#),
        "strictPluginOnlyCustomization"
    );
    assert!(status(r#"{"disableAllHooks": false}"#).is_null());
    assert!(status("not json").is_null());
}
