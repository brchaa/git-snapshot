use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

use super::{GitRepo, Oid, STASH_REF, TempIndexWorkspace, UntrackedMode};
use crate::error::Error;

fn run_git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .status()
        .expect("git command should execute");
    assert!(status.success(), "git {:?} failed", args);
}

fn git_stdout(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git command should execute");
    assert!(out.status.success(), "git {:?} failed", args);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Builds a stash-shaped commit with two parents and stores it in the reflog.
fn store_stash_shaped(repo: &GitRepo, head: &Oid, label: &str) {
    let tree = repo.commit_tree_oid(head.as_str()).expect("tree");
    let index_commit = repo
        .commit_tree(&tree, &[head], &format!("index on main: {label}"))
        .expect("index commit");
    let stash_commit = repo
        .commit_tree(
            &tree,
            &[head, &index_commit],
            &format!("WIP on main: {label}"),
        )
        .expect("stash commit");
    repo.store_stash(&stash_commit, &format!("WIP on main: {label}"))
        .expect("store stash");
}

fn init_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    run_git(dir.path(), &["init", "-b", "main"]);
    run_git(dir.path(), &["config", "user.name", "Test User"]);
    run_git(dir.path(), &["config", "user.email", "test@example.com"]);
    fs::write(dir.path().join("README.md"), "init\n").expect("write");
    run_git(dir.path(), &["add", "README.md"]);
    run_git(dir.path(), &["commit", "-m", "initial commit"]);
    dir
}

#[test]
fn discover_fails_outside_git_worktree() {
    let dir = TempDir::new().expect("tempdir");
    let err = GitRepo::discover(dir.path()).expect_err("should fail outside git");
    assert!(matches!(err, Error::NotAGitWorktree));
}

#[test]
fn discover_from_subdirectory_resolves_worktree_root() {
    let dir = init_repo();
    let subdir = dir.path().join("nested/inner");
    fs::create_dir_all(&subdir).expect("create subdir");
    fs::write(dir.path().join("README.md"), "modified-from-root\n").expect("write");

    let repo = GitRepo::discover(&subdir).expect("discover from subdir");
    let head = repo.head_commit().expect("head commit");
    let head_tree = repo.commit_tree_oid(head.as_str()).expect("head tree");
    let trees = repo
        .capture_trees(true, UntrackedMode::Excluded)
        .expect("capture worktree tree");
    assert_ne!(trees.worktree.expect("worktree tree"), head_tree);
}

#[test]
fn temp_index_workspace_cleans_up_on_drop() {
    let dir = {
        let workspace = TempIndexWorkspace::new().expect("workspace");
        let worktree_path = workspace.worktree_index_path();
        assert!(!worktree_path.exists());
        worktree_path.parent().expect("parent dir").to_path_buf()
    };
    assert!(!dir.exists());
}

#[test]
fn capture_trees_handles_spaces_in_untracked_filenames() {
    let dir = init_repo();
    let file_path = dir.path().join("hello world.txt");
    fs::write(&file_path, "spaced content\n").expect("write");

    let repo = GitRepo::discover(dir.path()).expect("discover");
    let trees = repo
        .capture_trees(false, UntrackedMode::Normal)
        .expect("capture untracked tree");
    let tree_oid = trees.untracked.expect("should contain untracked file");

    let ls_tree = Command::new("git")
        .args(["ls-tree", "--name-only", tree_oid.as_str()])
        .current_dir(dir.path())
        .output()
        .expect("ls-tree");
    assert!(ls_tree.status.success());
    let listed = String::from_utf8_lossy(&ls_tree.stdout);
    assert_eq!(listed.trim(), "hello world.txt");
}

#[test]
fn capture_trees_unions_untracked_and_ignored_files_in_all_mode() {
    let dir = init_repo();
    let root = dir.path();
    fs::write(root.join(".gitignore"), "*.log\n").expect("write");
    run_git(root, &["add", ".gitignore"]);
    run_git(root, &["commit", "-m", "ignore logs"]);
    fs::write(root.join("debug.log"), "ignored\n").expect("write");
    fs::write(root.join("notes.txt"), "untracked\n").expect("write");

    let repo = GitRepo::discover(root).expect("discover");
    let normal = repo
        .capture_trees(false, UntrackedMode::Normal)
        .expect("normal")
        .untracked
        .expect("normal untracked tree");
    let listed = git_stdout(root, &["ls-tree", "-r", "--name-only", normal.as_str()]);
    assert_eq!(listed, "notes.txt");

    let all = repo
        .capture_trees(false, UntrackedMode::All)
        .expect("all")
        .untracked
        .expect("all untracked tree");
    let listed = git_stdout(root, &["ls-tree", "-r", "--name-only", all.as_str()]);
    assert!(listed.contains("notes.txt"));
    assert!(listed.contains("debug.log"));
}

#[test]
fn capture_trees_reports_no_untracked_tree_when_nothing_is_selected() {
    let dir = init_repo();
    let repo = GitRepo::discover(dir.path()).expect("discover");
    let trees = repo
        .capture_trees(false, UntrackedMode::Normal)
        .expect("normal");
    assert!(trees.untracked.is_none());
}

#[test]
fn commit_tree_skips_signing_even_when_repository_requires_it() {
    let dir = init_repo();
    let root = dir.path();
    run_git(root, &["config", "commit.gpgsign", "true"]);
    run_git(root, &["config", "gpg.program", "false"]);

    let repo = GitRepo::discover(root).expect("discover");
    let head = repo.head_commit().expect("head");
    let tree = repo.commit_tree_oid(head.as_str()).expect("tree");
    let oid = repo
        .commit_tree(&tree, &[&head], "unsigned snapshot")
        .expect("commit-tree must not attempt signing");
    assert_eq!(
        git_stdout(root, &["log", "-1", "--format=%s", oid.as_str()]),
        "unsigned snapshot"
    );
}

#[test]
fn store_and_list_stashes_round_trip_through_the_reflog() {
    let dir = init_repo();
    let root = dir.path();
    let repo = GitRepo::discover(root).expect("discover");
    let head = repo.head_commit().expect("head");

    assert!(repo.list_stashes().expect("empty reflog").is_empty());
    assert_eq!(repo.resolve_commit(STASH_REF).expect("resolve"), None);

    store_stash_shaped(&repo, &head, "first");
    store_stash_shaped(&repo, &head, "second");

    let entries = repo.list_stashes().expect("list");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].index, 0);
    assert_eq!(entries[0].subject, "WIP on main: second");
    assert_eq!(entries[1].index, 1);
    assert_eq!(entries[1].subject, "WIP on main: first");
    let stored = repo
        .resolve_commit("stash@{0}")
        .expect("resolve")
        .expect("entry");
    assert_eq!(entries[0].oid, stored);
    assert!(!entries[0].relative_date.is_empty());

    assert_eq!(
        git_stdout(root, &["stash", "list"]).lines().count(),
        2,
        "git stash list must see the entries"
    );
}

#[test]
fn drop_stash_removes_the_selected_reflog_entry() {
    let dir = init_repo();
    let root = dir.path();
    let repo = GitRepo::discover(root).expect("discover");
    let head = repo.head_commit().expect("head");

    store_stash_shaped(&repo, &head, "first");
    store_stash_shaped(&repo, &head, "second");

    let older = repo.list_stashes().expect("list")[1].oid.clone();
    assert!(
        repo.drop_stash("stash@{1}", &older)
            .expect("drop older entry")
    );
    let entries = repo.list_stashes().expect("list");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].subject, "WIP on main: second");
}

#[test]
fn drop_stash_refuses_to_delete_an_entry_that_moved() {
    let dir = init_repo();
    let root = dir.path();
    let repo = GitRepo::discover(root).expect("discover");
    let head = repo.head_commit().expect("head");

    store_stash_shaped(&repo, &head, "first");
    store_stash_shaped(&repo, &head, "second");

    let older = repo.list_stashes().expect("list")[1].oid.clone();
    assert!(
        !repo
            .drop_stash("stash@{0}", &older)
            .expect("guard must not fail"),
        "mismatched expectation must keep the entry"
    );
    assert_eq!(repo.list_stashes().expect("list").len(), 2);

    let newest = repo.list_stashes().expect("list")[0].oid.clone();
    assert!(repo.drop_stash("stash@{0}", &newest).expect("drop"));
    let entries = repo.list_stashes().expect("list");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].subject, "WIP on main: first");
}

#[test]
fn head_summary_matches_git_log_format() {
    let dir = init_repo();
    let root = dir.path();
    let repo = GitRepo::discover(root).expect("discover");
    assert_eq!(
        repo.head_summary().expect("summary"),
        git_stdout(root, &["log", "-1", "--format=%h %s", "HEAD", "--"])
    );
    assert!(repo.current_branch().expect("branch").is_some());
}

#[test]
fn stash_has_index_changes_returns_false_for_non_stash_commit() {
    let dir = init_repo();
    let repo = GitRepo::discover(dir.path()).expect("discover");
    let head = repo.head_commit().expect("head");
    assert!(
        !repo
            .stash_has_index_changes(&head)
            .expect("non-stash commit should not error")
    );
}
