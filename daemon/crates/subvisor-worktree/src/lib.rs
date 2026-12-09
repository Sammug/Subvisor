//! Git worktree isolation for Subvisor-run agents.
//!
//! Each worktree lives at `<repo>/.subvisor/worktrees/<agent_id>` on branch
//! `subvisor/<agent_id>`. All git calls are blocking `std::process::Command`s with
//! `GIT_TERMINAL_PROMPT=0`; call from `spawn_blocking` in async code.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum WorktreeError {
    #[error("not a git repository: {0}")]
    NotARepo(String),
    #[error("worktree has uncommitted changes")]
    Dirty(Vec<String>),
    #[error("git failed: {0}")]
    Git(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

fn git(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).env("GIT_TERMINAL_PROMPT", "0");
    c
}

/// Runs `cmd`, returning trimmed stdout, or `Git(stderr)` on failure.
fn run(mut cmd: Command) -> Result<String, WorktreeError> {
    let out = cmd.output()?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(WorktreeError::Git(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ))
    }
}

/// The top level of the repository containing `dir`.
pub fn repo_root(dir: &Path) -> Result<PathBuf, WorktreeError> {
    let mut cmd = git(dir);
    cmd.args(["rev-parse", "--show-toplevel"]);
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(WorktreeError::NotARepo(dir.display().to_string()));
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        return Err(WorktreeError::NotARepo(dir.display().to_string()));
    }
    Ok(PathBuf::from(s))
}

/// The checked-out branch of `dir`, or `None` (detached HEAD, not a repo).
pub fn current_branch(dir: &Path) -> Option<String> {
    let mut cmd = git(dir);
    cmd.args(["rev-parse", "--abbrev-ref", "HEAD"]);
    let b = run(cmd).ok()?;
    (!b.is_empty() && b != "HEAD").then_some(b)
}

/// Make sure `.subvisor/` is in the repository's `info/exclude` (once).
fn ensure_excluded(repo: &Path) -> Result<(), WorktreeError> {
    let mut cmd = git(repo);
    cmd.args(["rev-parse", "--path-format=absolute", "--git-common-dir"]);
    let common = PathBuf::from(run(cmd)?);
    let exclude = common.join("info").join("exclude");
    let existing = std::fs::read_to_string(&exclude).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == ".subvisor/") {
        return Ok(());
    }
    std::fs::create_dir_all(common.join("info"))?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&exclude)?;
    if !existing.is_empty() && !existing.ends_with('\n') {
        f.write_all(b"\n")?;
    }
    f.write_all(b".subvisor/\n")?;
    Ok(())
}

fn validate_id(agent_id: &str) -> Result<(), WorktreeError> {
    if agent_id.is_empty()
        || !agent_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(WorktreeError::Git(format!("invalid agent id {agent_id:?}")));
    }
    Ok(())
}

/// Delete the branch `subvisor/<agent_id>` (e.g. after a failed dispatch).
pub fn delete_branch(repo: &Path, agent_id: &str) -> Result<(), WorktreeError> {
    validate_id(agent_id)?;
    let mut cmd = git(repo);
    cmd.args(["branch", "-D", &format!("subvisor/{agent_id}")]);
    run(cmd).map(|_| ())
}

/// Create `<repo>/.subvisor/worktrees/<agent_id>` on a new branch `subvisor/<agent_id>`.
pub fn add(repo: &Path, agent_id: &str) -> Result<PathBuf, WorktreeError> {
    validate_id(agent_id)?;
    ensure_excluded(repo)?;
    let path = repo.join(".subvisor").join("worktrees").join(agent_id);
    let mut cmd = git(repo);
    cmd.args(["worktree", "add"])
        .arg(&path)
        .args(["-b", &format!("subvisor/{agent_id}")]);
    run(cmd)?;
    Ok(path)
}

/// Paths from `git status --porcelain` in `wt`.
pub fn changed_files(wt: &Path) -> Result<Vec<String>, WorktreeError> {
    let mut cmd = git(wt);
    cmd.args(["status", "--porcelain"]);
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(WorktreeError::Git(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.len() > 3)
        .map(|l| l[3..].to_string())
        .collect())
}

/// Remove the worktree `wt` of `repo`, keeping its branch. Refuses with
/// `Dirty` when there are changes and `!force`.
pub fn remove(repo: &Path, wt: &Path, force: bool) -> Result<(), WorktreeError> {
    if !force {
        let changed = changed_files(wt)?;
        if !changed.is_empty() {
            return Err(WorktreeError::Dirty(changed));
        }
    }
    let mut cmd = git(repo);
    cmd.args(["worktree", "remove"]);
    if force {
        cmd.arg("--force");
    }
    cmd.arg(wt);
    run(cmd).map(|_| ())
}
