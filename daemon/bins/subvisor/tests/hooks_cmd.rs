//! `subvisor hooks install|uninstall|status` against a fake `claude` that records its argv.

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

    fn subvisor(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_subvisor"));
        c.args(args)
            .arg("--claude-bin")
            .arg(fake())
            .env("SUBVISOR_HOME", self.home.path())
            .env("FAKE_CLAUDE_LOG", &self.log)
            .env(
                "SUBVISOR_MANAGED_SETTINGS_PATH",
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
    let out = e.subvisor(&["hooks", "install"], &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let dir = e.plugin_dir();
    assert_eq!(
        e.calls(),
        vec![
            format!("plugin marketplace add {}", dir.display()),
            "plugin install subvisor@subvisor-local".to_string(),
            "plugin list".to_string(),
        ]
    );
    assert!(dir.join("hooks/hooks.json").exists());
    assert!(stdout(&out).contains(
        "Subvisor hooks installed. New Claude Code sessions will report to Subvisor; \
         restart running sessions to include them."
    ));
}

#[test]
fn install_tolerates_already_added_marketplace() {
    let e = Env::new();
    let out = e.subvisor(
        &["hooks", "install"],
        &[
            ("FAKE_CLAUDE_FAIL_ON", "marketplace add"),
            (
                "FAKE_CLAUDE_FAIL_MSG",
                "Marketplace 'subvisor-local' is already added",
            ),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(e.calls().len(), 3);
}

#[test]
fn install_removes_the_legacy_helm_plugin() {
    let e = Env::new();
    let out = e.subvisor(
        &["hooks", "install"],
        &[(
            "FAKE_CLAUDE_LIST",
            "Installed plugins:\n  helm@helm-local\n    Status: enabled",
        )],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        e.calls()[2..],
        [
            "plugin list",
            "plugin uninstall helm@helm-local",
            "plugin marketplace remove helm-local"
        ]
    );
    assert!(stdout(&out).contains("Removed the old Helm hooks plugin (helm@helm-local)."));
}

#[test]
fn legacy_removal_failure_only_warns() {
    let e = Env::new();
    let out = e.subvisor(
        &["hooks", "install"],
        &[
            ("FAKE_CLAUDE_LIST", "helm@helm-local"),
            ("FAKE_CLAUDE_FAIL_ON", "uninstall helm@helm-local"),
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("claude plugin uninstall helm@helm-local"),
        "{err}"
    );
    assert!(stdout(&out).contains("Subvisor hooks installed"));
}

#[test]
fn install_failure_prints_manual_commands() {
    let e = Env::new();
    let out = e.subvisor(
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
        err.contains("claude plugin install subvisor@subvisor-local"),
        "{err}"
    );
    assert!(!stdout(&out).contains("Subvisor hooks installed"));
}

#[test]
fn uninstall_runs_uninstall_then_marketplace_remove() {
    let e = Env::new();
    let out = e.subvisor(&["hooks", "uninstall"], &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        e.calls(),
        vec![
            "plugin uninstall subvisor@subvisor-local",
            "plugin marketplace remove subvisor-local"
        ]
    );
}

fn materialize(e: &Env) {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_subvisor"));
    subvisor_client::materialize_plugin(&e.plugin_dir(), &bin).unwrap();
}

#[test]
fn status_json_shape() {
    let e = Env::new();
    materialize(&e);
    let out = e.subvisor(
        &["hooks", "status", "--json"],
        &[("FAKE_CLAUDE_LIST", "subvisor@subvisor-local  1.0  enabled")],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v: serde_json::Value = serde_json::from_str(stdout(&out).trim()).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"installed": true, "subvisorPathOk": true, "blockedByPolicy": null})
    );

    // Not installed, and the subvisor path in hooks.json is gone.
    let e2 = Env::new();
    let bad = e2.plugin_dir();
    materialize(&e2);
    let p = bad.join("hooks/hooks.json");
    let s = std::fs::read_to_string(&p).unwrap();
    let subvisor = std::fs::canonicalize(env!("CARGO_BIN_EXE_subvisor")).unwrap();
    std::fs::write(
        &p,
        s.replace(subvisor.to_str().unwrap(), "/nonexistent/subvisor"),
    )
    .unwrap();
    let out = e2.subvisor(
        &["hooks", "status", "--json"],
        &[("FAKE_CLAUDE_LIST", "other@x")],
    );
    let v: serde_json::Value = serde_json::from_str(stdout(&out).trim()).unwrap();
    assert_eq!(v["installed"], false);
    assert_eq!(v["subvisorPathOk"], false);
}

#[test]
fn status_detects_policy_block() {
    let e = Env::new();
    materialize(&e);
    let managed = e.home.path().join("managed.json");
    let status = |content: &str| {
        std::fs::write(&managed, content).unwrap();
        let out = e.subvisor(
            &["hooks", "status", "--json"],
            &[
                ("SUBVISOR_MANAGED_SETTINGS_PATH", managed.to_str().unwrap()),
                ("FAKE_CLAUDE_LIST", "subvisor@subvisor-local"),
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
