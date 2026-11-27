//! Finding the user's installed `claude` binary.

use std::path::{Path, PathBuf};
use std::time::Duration;

fn is_executable(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Locate `claude`. An explicit override is authoritative: if it is not an executable
/// file the result is `None` (we never silently fall back to a different binary).
/// Otherwise: `HELM_CLAUDE_BIN`, `HELM_CLAUDE_BIN`, `PATH`, then well-known install dirs.
pub fn find_claude(override_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = override_path {
        return is_executable(p).then(|| p.to_path_buf());
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("HELM_CLAUDE_BIN").filter(|v| !v.is_empty()) {
        candidates.push(PathBuf::from(p));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|d| d.join("claude")));
    }
    candidates.push(PathBuf::from("/opt/homebrew/bin/claude"));
    candidates.push(PathBuf::from("/usr/local/bin/claude"));
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".local/bin/claude"));
        candidates.push(home.join(".claude/local/claude"));
    }
    candidates.into_iter().find(|p| is_executable(p))
}

/// Runs `<bin> --version` (5 s timeout) and returns the first whitespace token.
pub async fn claude_version(bin: &Path) -> Option<String> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("--version")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .map(str::to_string)
}
