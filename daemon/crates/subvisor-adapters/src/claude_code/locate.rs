//! Finding the user's installed `claude` binary.

use std::ffi::OsString;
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

/// Locate `claude`. An explicit override (`--claude-bin`) is authoritative: if it is not
/// an executable file the result is `None` (we never silently fall back to a different
/// binary). The `SUBVISOR_CLAUDE_BIN` environment variable is authoritative in the same way.
/// Otherwise: `PATH` (absolute entries only), then well-known install dirs.
pub fn find_claude(override_path: Option<&Path>) -> Option<PathBuf> {
    find_claude_in(
        override_path,
        std::env::var_os("SUBVISOR_CLAUDE_BIN"),
        std::env::var_os("PATH"),
    )
}

fn find_claude_in(
    override_path: Option<&Path>,
    env_bin: Option<OsString>,
    path_var: Option<OsString>,
) -> Option<PathBuf> {
    if let Some(p) = override_path {
        return is_executable(p).then(|| p.to_path_buf());
    }
    if let Some(p) = env_bin.filter(|v| !v.is_empty()) {
        let p = PathBuf::from(p);
        return is_executable(&p).then_some(p);
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = path_var {
        candidates.extend(
            std::env::split_paths(&path)
                .filter(|d| d.is_absolute())
                .map(|d| d.join("claude")),
        );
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(dir: &Path, name: &str, mode: u32) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    #[test]
    fn env_bin_is_authoritative() {
        let d = tempfile::tempdir().unwrap();
        let good = script(d.path(), "claude", 0o755);
        let path_var = Some(OsString::from(d.path()));
        // Set but missing/non-executable: no fall-through to PATH.
        let bad = script(d.path(), "bad", 0o644);
        assert_eq!(
            find_claude_in(None, Some(bad.into()), path_var.clone()),
            None
        );
        assert_eq!(
            find_claude_in(None, Some(d.path().join("nope").into()), path_var.clone()),
            None
        );
        // Set and executable: used.
        assert_eq!(
            find_claude_in(None, Some(good.clone().into()), None),
            Some(good)
        );
    }

    #[test]
    fn empty_and_relative_path_entries_are_skipped() {
        let d = tempfile::tempdir().unwrap();
        script(d.path(), "claude", 0o755);
        let saved = std::env::current_dir().unwrap();
        // A relative entry that would resolve to the executable must be ignored.
        let rel = pathdiff(&saved, d.path());
        let path_var = std::env::join_paths([PathBuf::new(), PathBuf::from("."), rel]).unwrap();
        // Only meaningful if no well-known install exists on this machine.
        let found = find_claude_in(None, None, Some(path_var));
        if let Some(f) = found {
            assert!(f.is_absolute(), "{f:?}");
            assert!(!f.starts_with(d.path()));
        }
        // An absolute entry is honoured.
        let abs = std::env::join_paths([d.path()]).unwrap();
        assert_eq!(
            find_claude_in(None, None, Some(abs)),
            Some(d.path().join("claude"))
        );
    }

    /// A relative path from `from` to `to` (both absolute, no symlink handling needed here).
    fn pathdiff(from: &Path, to: &Path) -> PathBuf {
        let ups = from.components().count() - 1;
        let mut p = PathBuf::new();
        for _ in 0..ups {
            p.push("..");
        }
        p.push(to.strip_prefix("/").unwrap());
        p
    }
}
