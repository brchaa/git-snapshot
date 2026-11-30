use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

use super::{ApplyOutcome, PopOutcome, SnapshotKind, SnapshotStore, StashRef};
use crate::error::Error;
use crate::git::{GitRepo, UntrackedMode};

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git command should run");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn init_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    run_git(dir.path(), &["init", "-b", "main"]);
    run_git(dir.path(), &["config", "user.name", "Test User"]);
    run_git(dir.path(), &["config", "user.email", "test@example.com"]);
    fs::write(dir.path().join("tracked.txt"), "base\n").expect("write");
    fs::write(dir.path().join("other.txt"), "other-base\n").expect("write");
    run_git(dir.path(), &["add", "tracked.txt", "other.txt"]);
    run_git(dir.path(), &["commit", "-m", "initial commit"]);
    dir
}

fn assert_fsck_clean(dir: &Path) {
    let out = Command::new("git")
        .args(["fsck", "--strict"])
        .current_dir(dir)
        .output()
        .expect("git fsck");
    assert!(
        out.status.success(),
        "git fsck --strict failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn reflog_subjects(dir: &Path) -> Vec<String> {
    run_git(dir, &["reflog", "show", "--format=%gs", "refs/stash"])
        .lines()
        .map(|line| line.to_string())
        .collect()
}

#[test]
fn every_snapshot_kind_is_non_destructive_and_lands_in_the_stash_reflog() {
    let kinds = [
        (
            SnapshotKind::Both {
                untracked: UntrackedMode::Excluded,
            },
            "WIP on main: ",
        ),
        (
            SnapshotKind::Both {
                untracked: UntrackedMode::Normal,
            },
            "WIP on main: ",
        ),
        (
            SnapshotKind::Both {
                untracked: UntrackedMode::All,
            },
            "WIP on main: ",
        ),
        (SnapshotKind::Index, "WIP on main: "),
        (
            SnapshotKind::Worktree {
                untracked: UntrackedMode::Excluded,
            },
            "WIP on main: ",
        ),
        (
            SnapshotKind::Worktree {
                untracked: UntrackedMode::Normal,
            },
            "WIP on main: ",
        ),
        (
            SnapshotKind::Worktree {
                untracked: UntrackedMode::All,
            },
            "WIP on main: ",
        ),
    ];

    for (kind, expected_prefix) in kinds {
        let dir = init_repo();
        let root = dir.path();

        fs::write(root.join("tracked.txt"), "staged\n").expect("write");
        run_git(root, &["add", "tracked.txt"]);
        fs::write(root.join("tracked.txt"), "staged\nunstaged\n").expect("write");
        fs::write(root.join("untracked file.txt"), "new-untracked\n").expect("write");

        let index_before = run_git(root, &["diff", "--cached"]);
        let worktree_before = fs::read_to_string(root.join("tracked.txt")).expect("read");

        let store = SnapshotStore::new(GitRepo::discover(root).expect("discover"));
        let created = store.create(kind).expect("create snapshot");

        assert_eq!(created.stash, StashRef::LATEST);
        assert_eq!(run_git(root, &["diff", "--cached"]), index_before);
        assert_eq!(
            fs::read_to_string(root.join("tracked.txt")).expect("read"),
            worktree_before
        );
        assert!(root.join("untracked file.txt").exists());
        assert_fsck_clean(root);

        let subjects = reflog_subjects(root);
        assert_eq!(subjects.len(), 1, "one reflog entry for {kind:?}");
        assert!(
            subjects[0].starts_with(expected_prefix),
            "unexpected subject {:?} for {kind:?}",
            subjects[0]
        );

        let stash_list = run_git(root, &["stash", "list"]);
        assert_eq!(stash_list.lines().count(), 1);
    }
}

#[test]
fn messages_follow_magit_conventions() {
    let dir = init_repo();
    let root = dir.path();
    let summary = format!(
        "main: {}",
        run_git(root, &["log", "-1", "--format=%h %s", "HEAD", "--"]).trim()
    );

    fs::write(root.join("tracked.txt"), "staged\n").expect("write");
    run_git(root, &["add", "tracked.txt"]);
    fs::write(root.join("tracked.txt"), "staged\nunstaged\n").expect("write");
    fs::write(root.join("untracked.txt"), "untracked\n").expect("write");

    let store = SnapshotStore::new(GitRepo::discover(root).expect("discover"));
    let both = store
        .create(SnapshotKind::Both {
            untracked: UntrackedMode::Normal,
        })
        .expect("both");
    assert_eq!(
        run_git(root, &["log", "-1", "--format=%s", both.oid.as_str()]),
        format!("WIP on {summary}\n")
    );
    assert_eq!(
        run_git(
            root,
            &[
                "log",
                "-1",
                "--format=%s",
                &format!("{}^2", both.oid.as_str())
            ]
        ),
        format!("index on {summary}\n")
    );
    assert_eq!(
        run_git(
            root,
            &[
                "log",
                "-1",
                "--format=%s",
                &format!("{}^3", both.oid.as_str())
            ]
        ),
        format!("untracked files on {summary}\n")
    );

    let worktree = store
        .create(SnapshotKind::Worktree {
            untracked: UntrackedMode::Excluded,
        })
        .expect("worktree");
    assert_eq!(
        run_git(
            root,
            &[
                "log",
                "-1",
                "--format=%s",
                &format!("{}^1", worktree.oid.as_str())
            ]
        ),
        "pre-stash index\n"
    );
    assert_eq!(
        run_git(
            root,
            &[
                "log",
                "-1",
                "--format=%s",
                &format!("{}^2", worktree.oid.as_str())
            ]
        ),
        format!("index on {summary}\n")
    );
}

#[test]
fn detached_head_uses_magit_no_branch_label() {
    let dir = init_repo();
    let root = dir.path();
    run_git(root, &["checkout", "--detach", "HEAD"]);
    fs::write(root.join("tracked.txt"), "detached-change\n").expect("write");

    let store = SnapshotStore::new(GitRepo::discover(root).expect("discover"));
    store
        .create(SnapshotKind::Worktree {
            untracked: UntrackedMode::Excluded,
        })
        .expect("detached snapshot");

    let subjects = reflog_subjects(root);
    assert!(
        subjects[0].starts_with("WIP on (no branch): "),
        "unexpected subject {:?}",
        subjects[0]
    );
}

#[test]
fn all_mode_captures_ignored_files_and_normal_mode_skips_them() {
    let dir = init_repo();
    let root = dir.path();
    fs::write(root.join(".gitignore"), "*.log\n").expect("write");
    run_git(root, &["add", ".gitignore"]);
    run_git(root, &["commit", "-m", "ignore logs"]);

    fs::write(root.join("debug.log"), "ignored-body\n").expect("write");
    fs::write(root.join("notes.txt"), "untracked-body\n").expect("write");

    let store = SnapshotStore::new(GitRepo::discover(root).expect("discover"));
    store
        .create(SnapshotKind::Worktree {
            untracked: UntrackedMode::Normal,
        })
        .expect("normal");
    let normal = store.list().expect("list")[0].oid.clone();
    let normal_untracked = run_git(
        root,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            &format!("{}^3", normal.as_str()),
        ],
    );
    assert!(normal_untracked.contains("notes.txt"));
    assert!(!normal_untracked.contains("debug.log"));

    store
        .create(SnapshotKind::Worktree {
            untracked: UntrackedMode::All,
        })
        .expect("all");
    let all = store.list().expect("list")[0].oid.clone();
    let all_untracked = run_git(
        root,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            &format!("{}^3", all.as_str()),
        ],
    );
    assert!(all_untracked.contains("notes.txt"));
    assert!(all_untracked.contains("debug.log"));

    run_git(root, &["reset", "--hard", "HEAD"]);
    fs::remove_file(root.join("debug.log")).expect("remove ignored");
    fs::remove_file(root.join("notes.txt")).expect("remove untracked");
    store.apply(Some("stash@{0}")).expect("apply all");
    assert_eq!(
        fs::read_to_string(root.join("debug.log")).expect("read ignored"),
        "ignored-body\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("notes.txt")).expect("read untracked"),
        "untracked-body\n"
    );
}

#[test]
fn snapshots_ignore_commit_signing_configuration() {
    let dir = init_repo();
    let root = dir.path();
    run_git(root, &["config", "commit.gpgsign", "true"]);
    run_git(root, &["config", "gpg.program", "false"]);
    fs::write(root.join("tracked.txt"), "signed-config-change\n").expect("write");

    let store = SnapshotStore::new(GitRepo::discover(root).expect("discover"));
    store
        .create(SnapshotKind::Worktree {
            untracked: UntrackedMode::Excluded,
        })
        .expect("snapshot must not attempt signing");
}

#[test]
fn same_file_staged_and_unstaged_isolation_for_both_index_and_worktree() {
    let dir = init_repo();
    let root = dir.path();
    let base_content = "line1\nline2\nline3\nline4\nline5\nline6\n";
    let staged_content = "line1-staged\nline2\nline3\nline4\nline5\nline6\n";
    let both_content = "line1-staged\nline2\nline3\nline4\nline5\nline6-unstaged\n";
    let worktree_only_restored = "line1\nline2\nline3\nline4\nline5\nline6-unstaged\n";

    fs::write(root.join("tracked.txt"), base_content).expect("write");
    run_git(root, &["commit", "-am", "multiline base"]);

    fs::write(root.join("tracked.txt"), staged_content).expect("write");
    run_git(root, &["add", "tracked.txt"]);
    fs::write(root.join("tracked.txt"), both_content).expect("write");
    fs::write(root.join("extra.txt"), "untracked-body\n").expect("write");

    let store = SnapshotStore::new(GitRepo::discover(root).expect("discover"));
    store
        .create(SnapshotKind::Both {
            untracked: UntrackedMode::Normal,
        })
        .expect("both");
    store.create(SnapshotKind::Index).expect("index");
    store
        .create(SnapshotKind::Worktree {
            untracked: UntrackedMode::Normal,
        })
        .expect("worktree");

    let entries = store.list().expect("list");
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].stash, StashRef(0));
    assert_eq!(entries[0].stash.selector(), "stash@{0}");
    assert_eq!(entries[2].stash.selector(), "stash@{2}");

    run_git(root, &["reset", "--hard", "HEAD"]);
    fs::remove_file(root.join("extra.txt")).expect("remove untracked");
    let index_snapshot = entries[1].clone();
    assert_eq!(
        store.apply(Some("stash@{1}")).expect("apply index"),
        ApplyOutcome::Applied {
            stash: index_snapshot.stash,
            oid: index_snapshot.oid,
        }
    );
    assert_eq!(
        fs::read_to_string(root.join("tracked.txt")).expect("read"),
        staged_content
    );
    assert!(!run_git(root, &["diff", "--cached"]).is_empty());
    assert!(run_git(root, &["diff"]).is_empty());
    assert!(!root.join("extra.txt").exists());

    run_git(root, &["reset", "--hard", "HEAD"]);
    store.apply(Some("stash@{0}")).expect("apply worktree");
    assert_eq!(
        fs::read_to_string(root.join("tracked.txt")).expect("read"),
        worktree_only_restored
    );
    assert!(run_git(root, &["diff", "--cached"]).is_empty());
    assert_eq!(
        fs::read_to_string(root.join("extra.txt")).expect("read"),
        "untracked-body\n"
    );

    run_git(root, &["reset", "--hard", "HEAD"]);
    fs::remove_file(root.join("extra.txt")).expect("remove untracked");
    store.apply(Some("stash@{2}")).expect("apply both");
    assert_eq!(
        fs::read_to_string(root.join("tracked.txt")).expect("read"),
        both_content
    );
    assert!(!run_git(root, &["diff", "--cached"]).is_empty());
    assert!(!run_git(root, &["diff"]).is_empty());
    assert_eq!(
        fs::read_to_string(root.join("extra.txt")).expect("read"),
        "untracked-body\n"
    );
}

#[test]
fn apply_and_pop_handle_index_fallback_and_reflog_preservation() {
    let dir = init_repo();
    let root = dir.path();
    fs::write(root.join("tracked.txt"), "1\n2\n3\n4\n5\n").expect("write");
    run_git(root, &["commit", "-am", "five lines"]);

    fs::write(root.join("tracked.txt"), "1-snap\n2\n3\n4\n5\n").expect("write");
    run_git(root, &["add", "tracked.txt"]);
    fs::write(root.join("other.txt"), "snap-unstaged\n").expect("write");

    let store = SnapshotStore::new(GitRepo::discover(root).expect("discover"));
    store
        .create(SnapshotKind::Both {
            untracked: UntrackedMode::Excluded,
        })
        .expect("create clean-pop");

    run_git(root, &["reset", "--hard", "HEAD"]);
    let popped = store.pop(None).expect("pop latest");
    assert!(matches!(popped, PopOutcome::Popped { .. }));
    assert!(store.list().expect("list").is_empty());

    fs::write(root.join("tracked.txt"), "1-snap\n2\n3\n4\n5\n").expect("write");
    run_git(root, &["add", "tracked.txt"]);
    fs::write(root.join("other.txt"), "snap-unstaged\n").expect("write");
    store
        .create(SnapshotKind::Both {
            untracked: UntrackedMode::Excluded,
        })
        .expect("create fallback-snap");

    run_git(root, &["reset", "--hard", "HEAD"]);
    fs::write(root.join("tracked.txt"), "1\n2\n3-current\n4\n5\n").expect("write");
    run_git(root, &["add", "tracked.txt"]);

    let apply_outcome = store.apply(None).expect("apply latest fallback");
    assert!(matches!(
        apply_outcome,
        ApplyOutcome::AppliedWithoutIndex { .. }
    ));
    assert_eq!(store.list().expect("list").len(), 1);
    assert_eq!(
        fs::read_to_string(root.join("tracked.txt")).expect("read"),
        "1-snap\n2\n3-current\n4\n5\n"
    );

    run_git(root, &["reset", "--hard", "HEAD"]);
    fs::write(root.join("tracked.txt"), "1\n2\n3-current\n4\n5\n").expect("write");
    run_git(root, &["add", "tracked.txt"]);

    let pop_outcome = store.pop(Some("stash@{0}")).expect("pop fallback");
    assert!(matches!(
        pop_outcome,
        PopOutcome::AppliedWithoutIndexKept { .. }
    ));
    assert_eq!(store.list().expect("list").len(), 1);
    assert_eq!(
        fs::read_to_string(root.join("tracked.txt")).expect("read"),
        "1-snap\n2\n3-current\n4\n5\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("other.txt")).expect("read"),
        "snap-unstaged\n"
    );
}

#[test]
fn pop_with_worktree_conflict_fails_and_preserves_snapshot() {
    let dir = init_repo();
    let root = dir.path();

    fs::write(root.join("tracked.txt"), "from-snapshot\n").expect("write");
    let store = SnapshotStore::new(GitRepo::discover(root).expect("discover"));
    store
        .create(SnapshotKind::Worktree {
            untracked: UntrackedMode::Excluded,
        })
        .expect("create");

    fs::write(root.join("tracked.txt"), "conflicting-local\n").expect("write");
    let err = store
        .pop(Some("stash@{0}"))
        .expect_err("should fail on worktree conflict");
    assert!(matches!(err, Error::GitCommandFailed { .. }));
    assert_eq!(store.list().expect("list").len(), 1);
}

#[test]
fn list_orders_newest_first_and_default_targets_latest_snapshot() {
    let dir = init_repo();
    let root = dir.path();
    let store = SnapshotStore::new(GitRepo::discover(root).expect("discover"));
    assert!(store.list().expect("empty list").is_empty());

    fs::write(root.join("tracked.txt"), "first-change\n").expect("write");
    store
        .create(SnapshotKind::Worktree {
            untracked: UntrackedMode::Excluded,
        })
        .expect("older");

    fs::write(root.join("tracked.txt"), "newer-change\n").expect("write");
    store
        .create(SnapshotKind::Worktree {
            untracked: UntrackedMode::Excluded,
        })
        .expect("newer");

    let entries = store.list().expect("list");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].stash, StashRef(0));
    assert_eq!(entries[1].stash, StashRef(1));
    assert!(entries[0].subject.starts_with("WIP on main: "));
    assert!(!entries[0].relative_date.is_empty());

    let dropped = store.drop(None).expect("drop latest");
    assert_eq!(dropped.stash, StashRef(0));
    let remaining = store.list().expect("list after drop");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].stash, StashRef(0));
    assert_eq!(remaining[0].subject, entries[1].subject);
}

#[test]
fn tracked_deletion_and_untracked_only_worktree_snapshot_restore_cleanly() {
    let dir = init_repo();
    let root = dir.path();
    let store = SnapshotStore::new(GitRepo::discover(root).expect("discover"));

    fs::write(root.join("only-untracked.txt"), "hello\n").expect("write");
    store
        .create(SnapshotKind::Worktree {
            untracked: UntrackedMode::Normal,
        })
        .expect("create untracked-only");
    assert_fsck_clean(root);

    fs::remove_file(root.join("only-untracked.txt")).expect("remove");
    store
        .apply(Some("stash@{0}"))
        .expect("apply untracked-only");
    assert_eq!(
        fs::read_to_string(root.join("only-untracked.txt")).expect("read"),
        "hello\n"
    );

    fs::remove_file(root.join("only-untracked.txt")).expect("remove");
    fs::remove_file(root.join("other.txt")).expect("delete tracked file");
    store
        .create(SnapshotKind::Worktree {
            untracked: UntrackedMode::Excluded,
        })
        .expect("create deleted-tracked");
    assert_fsck_clean(root);

    run_git(root, &["checkout", "--", "other.txt"]);
    assert!(root.join("other.txt").exists());
    store
        .apply(Some("stash@{0}"))
        .expect("apply deleted-tracked");
    assert!(!root.join("other.txt").exists());
}

#[test]
fn missing_invalid_and_non_stash_targets_report_expected_errors() {
    let dir = init_repo();
    let root = dir.path();
    let store = SnapshotStore::new(GitRepo::discover(root).expect("discover"));

    assert!(matches!(store.apply(None), Err(Error::NoSnapshots)));
    assert!(matches!(store.pop(None), Err(Error::NoSnapshots)));
    assert!(matches!(store.drop(None), Err(Error::NoSnapshots)));
    assert!(matches!(
        store.apply(Some("missing")),
        Err(Error::InvalidStashRef { .. })
    ));
    assert!(matches!(
        store.apply(Some("stash@{5}")),
        Err(Error::StashNotFound { index: 5 })
    ));
    assert!(matches!(
        store.drop(Some("stash@{5}")),
        Err(Error::StashNotFound { index: 5 })
    ));

    let head = run_git(root, &["rev-parse", "HEAD"]);
    run_git(
        root,
        &["update-ref", "--create-reflog", "refs/stash", head.trim()],
    );
    let err = store
        .apply(Some("stash@{0}"))
        .expect_err("non-stash commit should fail");
    assert!(
        matches!(
            err,
            Error::GitCommandFailed { ref command, .. } if command.starts_with("stash apply --index")
        ),
        "unexpected error {err:?}"
    );
}

#[test]
fn selectors_resolve_through_the_reflog_not_gits_revision_parser() {
    let dir = init_repo();
    let root = dir.path();
    let store = SnapshotStore::new(GitRepo::discover(root).expect("discover"));

    fs::write(root.join("tracked.txt"), "first-change\n").expect("write");
    store
        .create(SnapshotKind::Worktree {
            untracked: UntrackedMode::Excluded,
        })
        .expect("first");
    fs::write(root.join("tracked.txt"), "second-change\n").expect("write");
    store
        .create(SnapshotKind::Worktree {
            untracked: UntrackedMode::Excluded,
        })
        .expect("second");

    for target in ["stash@{2}", "stash@{100000000}", "stash@{99999999999}"] {
        assert!(
            matches!(store.apply(Some(target)), Err(Error::StashNotFound { .. })),
            "{target} must not resolve"
        );
        assert!(
            matches!(store.drop(Some(target)), Err(Error::StashNotFound { .. })),
            "{target} must not resolve"
        );
    }

    assert_eq!(store.list().expect("list").len(), 2);
    run_git(root, &["reset", "--hard", "HEAD"]);
    assert!(matches!(
        store.apply(Some("stash@{1}")),
        Ok(ApplyOutcome::Applied { .. })
    ));
    assert_eq!(
        fs::read_to_string(root.join("tracked.txt")).expect("read"),
        "first-change\n"
    );
}

#[test]
fn stash_ref_parses_short_long_and_bare_selectors() {
    assert_eq!(StashRef::parse("stash@{3}").expect("short"), StashRef(3));
    assert_eq!(
        StashRef::parse("refs/stash@{2}").expect("long"),
        StashRef(2)
    );
    assert_eq!(StashRef::parse("4").expect("bare"), StashRef(4));
    assert_eq!(StashRef::parse("0").expect("zero").selector(), "stash@{0}");
    assert_eq!(StashRef(7).to_string(), "stash@{7}");

    for invalid in ["", "main@{0}", "stash@{x}", "stash@{0", "-1"] {
        assert!(
            matches!(StashRef::parse(invalid), Err(Error::InvalidStashRef { .. })),
            "{invalid:?} should not parse"
        );
    }
}

#[test]
fn edge_cases_empty_unborn_and_unmerged() {
    let dir = init_repo();
    let root = dir.path();
    let store = SnapshotStore::new(GitRepo::discover(root).expect("discover"));

    let empty_err = store
        .create(SnapshotKind::Both {
            untracked: UntrackedMode::Excluded,
        })
        .expect_err("clean tree should fail");
    assert!(matches!(empty_err, Error::NothingToSnapshot));

    fs::write(root.join("tracked.txt"), "staged-then-reverted\n").expect("write");
    run_git(root, &["add", "tracked.txt"]);
    fs::write(root.join("tracked.txt"), "base\n").expect("revert worktree to base");
    store
        .create(SnapshotKind::Both {
            untracked: UntrackedMode::Excluded,
        })
        .expect("staged-then-reverted should still create snapshot");

    let unborn_dir = TempDir::new().expect("unborn dir");
    run_git(unborn_dir.path(), &["init", "-b", "main"]);
    let unborn_store = SnapshotStore::new(GitRepo::discover(unborn_dir.path()).expect("discover"));
    let unborn_err = unborn_store
        .create(SnapshotKind::Both {
            untracked: UntrackedMode::Normal,
        })
        .expect_err("unborn head should fail");
    assert!(matches!(unborn_err, Error::UnbornHead));

    let conflict_dir = init_repo();
    let croot = conflict_dir.path();
    run_git(croot, &["checkout", "-b", "side"]);
    fs::write(croot.join("tracked.txt"), "side\n").expect("write");
    run_git(croot, &["commit", "-am", "side"]);
    run_git(croot, &["checkout", "main"]);
    fs::write(croot.join("tracked.txt"), "main\n").expect("write");
    run_git(croot, &["commit", "-am", "main"]);
    let merge_out = Command::new("git")
        .args(["merge", "side"])
        .current_dir(croot)
        .output()
        .expect("merge");
    assert!(!merge_out.status.success());

    let conflict_store = SnapshotStore::new(GitRepo::discover(croot).expect("discover"));
    let unmerged_err = conflict_store
        .create(SnapshotKind::Both {
            untracked: UntrackedMode::Excluded,
        })
        .expect_err("unmerged index should fail");
    assert!(matches!(unmerged_err, Error::UnmergedIndex));
}
