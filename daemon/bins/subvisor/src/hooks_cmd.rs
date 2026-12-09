//! `subvisor hooks install|uninstall|status`: register Subvisor's Claude Code plugin through
//! `claude plugin ...`. Subvisor never writes Claude settings files; managed settings are
//! only read, to report a policy block.

use std::path::{Path, PathBuf};
use std::process::{ExitCode, Output};

use subvisor_adapters::claude_code::locate::find_claude;
use subvisor_client::{MARKETPLACE_NAME, PLUGIN_NAME, materialize_plugin};

const INSTALLED_MSG: &str = "Subvisor hooks installed. New Claude Code sessions will report to Subvisor; restart running sessions to include them.";

fn plugin_ref() -> String {
    format!("{PLUGIN_NAME}@{MARKETPLACE_NAME}")
}

fn plugin_dir(home: &Path) -> PathBuf {
    home.join("claude-plugin")
}

fn locate(claude_bin: Option<&Path>) -> Result<PathBuf, String> {
    find_claude(claude_bin).ok_or_else(|| {
        "Claude Code (claude) not found on PATH — install it, or pass --claude-bin / set SUBVISOR_CLAUDE_BIN"
            .to_string()
    })
}

/// Runs `claude <args>`; `Err` carries the failure text (spawn error or the command's output).
fn claude(bin: &Path, args: &[&str]) -> Result<Output, String> {
    let out = std::process::Command::new(bin)
        .args(args)
        .output()
        .map_err(|e| format!("could not run {}: {e}", bin.display()))?;
    if out.status.success() {
        Ok(out)
    } else {
        Err(format!(
            "{}{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        ))
    }
}

fn mentions(msg: &str, needles: &[&str]) -> bool {
    let m = msg.to_lowercase();
    needles.iter().any(|n| m.contains(n))
}

pub fn install(home: &Path, claude_bin: Option<&Path>) -> ExitCode {
    let dir = plugin_dir(home);
    let dir_s = dir.display().to_string();
    let manual = format!(
        "claude plugin marketplace add {dir_s}\nclaude plugin install {}",
        plugin_ref()
    );
    let fail = |why: &str| {
        eprintln!("error: {}", why.trim());
        eprintln!("Run these commands yourself to finish the install:\n{manual}");
        ExitCode::from(1)
    };
    let subvisor_bin = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return fail(&format!("cannot resolve the subvisor path: {e}")),
    };
    if let Err(e) = materialize_plugin(&dir, &subvisor_bin) {
        return fail(&format!("cannot write the plugin to {dir_s}: {e}"));
    }
    let bin = match locate(claude_bin) {
        Ok(b) => b,
        Err(e) => return fail(&e),
    };
    match claude(&bin, &["plugin", "marketplace", "add", &dir_s]) {
        Err(e) if !mentions(&e, &["already"]) => return fail(&e),
        _ => {}
    }
    match claude(&bin, &["plugin", "install", &plugin_ref()]) {
        Err(e) if !mentions(&e, &["already"]) => return fail(&e),
        _ => {}
    }
    println!("{INSTALLED_MSG}");
    remove_legacy(&bin);
    ExitCode::SUCCESS
}

/// The plugin registered before the rename (Subvisor was called Helm up to 0.2). Its hooks
/// run the old `helm` binary, so a machine that had it would fire both sets of hooks.
const LEGACY_PLUGIN: &str = "helm@helm-local";
const LEGACY_MARKETPLACE: &str = "helm-local";

/// Best effort: removes [`LEGACY_PLUGIN`] and its marketplace when `claude plugin list` shows
/// it. A failure only warns: the new hooks are installed either way.
fn remove_legacy(bin: &Path) {
    let Ok(list) = claude(bin, &["plugin", "list"]) else {
        return;
    };
    if !String::from_utf8_lossy(&list.stdout).contains(LEGACY_PLUGIN) {
        return;
    }
    let removed = claude(bin, &["plugin", "uninstall", LEGACY_PLUGIN]).and_then(|_| {
        claude(
            bin,
            &["plugin", "marketplace", "remove", LEGACY_MARKETPLACE],
        )
    });
    match removed {
        Ok(_) => println!("Removed the old Helm hooks plugin ({LEGACY_PLUGIN})."),
        Err(e) => eprintln!(
            "warning: could not remove the old Helm hooks plugin: {}\n\
             Remove it yourself:\nclaude plugin uninstall {LEGACY_PLUGIN}\n\
             claude plugin marketplace remove {LEGACY_MARKETPLACE}",
            e.trim()
        ),
    }
}

pub fn uninstall(claude_bin: Option<&Path>) -> ExitCode {
    let bin = match locate(claude_bin) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(1);
        }
    };
    let mut ok = true;
    let steps: [(&[&str], &str); 2] = [
        (
            &["plugin", "uninstall", &plugin_ref()],
            "claude plugin uninstall",
        ),
        (
            &["plugin", "marketplace", "remove", MARKETPLACE_NAME],
            "claude plugin marketplace remove",
        ),
    ];
    for (args, label) in steps {
        if let Err(e) = claude(&bin, args)
            && !mentions(
                &e,
                &["not found", "not installed", "does not exist", "no such"],
            )
        {
            eprintln!("error: {label} failed: {}", e.trim());
            ok = false;
        }
    }
    if ok {
        println!("Subvisor hooks uninstalled.");
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

pub fn status(home: &Path, claude_bin: Option<&Path>, json: bool) -> ExitCode {
    let installed = locate(claude_bin)
        .ok()
        .and_then(|b| claude(&b, &["plugin", "list"]).ok())
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).contains(&plugin_ref()));
    let subvisor_path_ok = subvisor_path_ok(&plugin_dir(home));
    let blocked = blocked_by_policy(&managed_settings_path());
    if json {
        let v = serde_json::json!({
            "installed": installed,
            "subvisorPathOk": subvisor_path_ok,
            "blockedByPolicy": blocked,
        });
        println!("{v}");
    } else {
        println!("installed:         {installed}");
        println!("subvisor path ok:      {subvisor_path_ok}");
        println!("blocked by policy: {}", blocked.as_deref().unwrap_or("no"));
        if !installed {
            println!("Run: subvisor hooks install");
        }
    }
    ExitCode::SUCCESS
}

/// Whether the subvisor binary named in the materialized `hooks.json` still exists.
fn subvisor_path_ok(plugin_dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(plugin_dir.join("hooks/hooks.json")) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    v["hooks"]
        .as_object()
        .and_then(|h| h.values().next())
        .and_then(|e| e[0]["hooks"][0]["command"].as_str())
        .and_then(leading_quoted_path)
        .is_some_and(|p| Path::new(&p).exists())
}

/// Undo the single-quoting `materialize_plugin` applies (`'` becomes `'\''`).
fn leading_quoted_path(cmd: &str) -> Option<String> {
    let mut rest = cmd.strip_prefix('\'')?;
    let mut out = String::new();
    loop {
        let i = rest.find('\'')?;
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        match rest.strip_prefix("\\''") {
            Some(r) => {
                out.push('\'');
                rest = r;
            }
            None => return Some(out),
        }
    }
}

fn managed_settings_path() -> PathBuf {
    if let Some(p) = std::env::var_os("SUBVISOR_MANAGED_SETTINGS_PATH") {
        return PathBuf::from(p);
    }
    if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/ClaudeCode/managed-settings.json")
    } else {
        PathBuf::from("/etc/claude-code/managed-settings.json")
    }
}

/// First policy key in the managed settings that blocks plugin hooks. Read-only; a missing
/// or unreadable file means not blocked.
fn blocked_by_policy(path: &Path) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    [
        "disableAllHooks",
        "allowManagedHooksOnly",
        "strictPluginOnlyCustomization",
    ]
    .into_iter()
    .find(|k| match &v[*k] {
        serde_json::Value::Null | serde_json::Value::Bool(false) => false,
        serde_json::Value::Array(a) => !a.is_empty(),
        _ => true,
    })
    .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquotes_embedded_single_quotes() {
        assert_eq!(
            leading_quoted_path(r#"'/a/b'\''c d' hook Stop"#).as_deref(),
            Some("/a/b'c d")
        );
        assert_eq!(leading_quoted_path("nope"), None);
    }
}
