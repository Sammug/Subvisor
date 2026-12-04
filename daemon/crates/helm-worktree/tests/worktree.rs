use std::path::{Path, PathBuf};
use std::process::Command;

use helm_worktree::{WorktreeError, add, changed_files, current_branch, remove, repo_root};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn temp_repo() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(d.path().join("a.txt"), "a").unwrap();
    git(d.path(), &["add", "."]);
    git(d.path(), &["commit", "-q", "-m", "init"]);
    let root = repo_root(d.path()).unwrap();
    (d, root)
}

#[test]
fn add_creates_worktree_and_branch() {
    let (_d, root) = temp_repo();
    let wt = add(&root, "ag_1").unwrap();
    assert_eq!(wt, root.join(".helm/worktrees/ag_1"));
    assert!(wt.join("a.txt").exists());
    assert_eq!(current_branch(&wt).as_deref(), Some("helm/ag_1"));
    assert_eq!(current_branch(&root).as_deref(), Some("main"));
    // `.helm/` is excluded, so the main checkout stays clean.
    assert!(changed_files(&root).unwrap().is_empty());
}

#[test]
fn exclude_line_added_once() {
    let (_d, root) = temp_repo();
    add(&root, "ag_1").unwrap();
    add(&root, "ag_2").unwrap();
    let ex = std::fs::read_to_string(root.join(".git/info/exclude")).unwrap();
    assert_eq!(ex.lines().filter(|l| l.trim() == ".helm/").count(), 1);
}

#[test]
fn not_a_repo_errors() {
    let d = tempfile::tempdir().unwrap();
    assert!(matches!(
        repo_root(d.path()),
        Err(WorktreeError::NotARepo(_))
    ));
    assert_eq!(current_branch(d.path()), None);
}

#[test]
fn remove_refuses_dirty_unless_forced() {
    let (_d, root) = temp_repo();
    let wt = add(&root, "ag_1").unwrap();
    std::fs::write(wt.join("new.txt"), "x").unwrap();
    match remove(&root, &wt, false) {
        Err(WorktreeError::Dirty(files)) => assert_eq!(files, vec!["new.txt".to_string()]),
        other => panic!("expected Dirty, got {other:?}"),
    }
    assert!(wt.exists());
    remove(&root, &wt, true).unwrap();
    assert!(!wt.exists());
}

#[test]
fn remove_keeps_branch() {
    let (_d, root) = temp_repo();
    let wt = add(&root, "ag_1").unwrap();
    remove(&root, &wt, false).unwrap();
    assert!(!wt.exists());
    assert_eq!(
        git(&root, &["branch", "--list", "helm/ag_1"]).trim(),
        "helm/ag_1"
    );
}
