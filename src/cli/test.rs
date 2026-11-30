use clap::Parser;

use super::{Cli, Command};
use crate::git::UntrackedMode;
use crate::snapshot::SnapshotKind;

fn parse_save(args: &[&str]) -> SnapshotKind {
    let cli = Cli::try_parse_from(args).expect("save command should parse");
    match cli.command {
        Command::Save(save_args) => save_args.into_snapshot_kind(),
        other => panic!("expected Command::Save, got {other:?}"),
    }
}

#[test]
fn parses_save_scopes_and_untracked_policies() {
    assert_eq!(
        parse_save(&["git-snapshot", "save"]),
        SnapshotKind::Both {
            untracked: UntrackedMode::Excluded,
        }
    );

    assert_eq!(
        parse_save(&["git-snapshot", "save", "--both", "-u"]),
        SnapshotKind::Both {
            untracked: UntrackedMode::Normal,
        }
    );

    assert_eq!(
        parse_save(&["git-snapshot", "save", "--include-untracked"]),
        SnapshotKind::Both {
            untracked: UntrackedMode::Normal,
        }
    );

    assert_eq!(
        parse_save(&["git-snapshot", "save", "-a"]),
        SnapshotKind::Both {
            untracked: UntrackedMode::All,
        }
    );

    assert_eq!(
        parse_save(&["git-snapshot", "save", "--all"]),
        SnapshotKind::Both {
            untracked: UntrackedMode::All,
        }
    );

    assert_eq!(
        parse_save(&["git-snapshot", "save", "--index"]),
        SnapshotKind::Index
    );

    assert_eq!(
        parse_save(&["git-snapshot", "save", "--worktree"]),
        SnapshotKind::Worktree {
            untracked: UntrackedMode::Excluded,
        }
    );

    assert_eq!(
        parse_save(&["git-snapshot", "save", "--worktree", "--include-untracked"]),
        SnapshotKind::Worktree {
            untracked: UntrackedMode::Normal,
        }
    );

    assert_eq!(
        parse_save(&["git-snapshot", "save", "--worktree", "-a"]),
        SnapshotKind::Worktree {
            untracked: UntrackedMode::All,
        }
    );
}

#[test]
fn rejects_conflicting_save_options() {
    for args in [
        &["git-snapshot", "save", "--index", "-u"][..],
        &["git-snapshot", "save", "--index", "-a"][..],
        &["git-snapshot", "save", "--index", "--worktree"][..],
        &["git-snapshot", "save", "--both", "--index"][..],
        &["git-snapshot", "save", "--both", "--worktree"][..],
        &["git-snapshot", "save", "-u", "-a"][..],
        &["git-snapshot", "save", "--include-untracked", "--all"][..],
    ] {
        let err = Cli::try_parse_from(args).expect_err("conflicting options must fail");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }
}

#[test]
fn save_no_longer_accepts_message_force_or_positional_names() {
    for args in [
        &["git-snapshot", "save", "-m", "wip"][..],
        &["git-snapshot", "save", "--message", "wip"][..],
        &["git-snapshot", "save", "-f"][..],
        &["git-snapshot", "save", "--force"][..],
        &["git-snapshot", "save", "my-name"][..],
    ] {
        let err = Cli::try_parse_from(args).expect_err("removed options must fail");
        assert_eq!(err.kind(), clap::error::ErrorKind::UnknownArgument);
    }
}

#[test]
fn parses_apply_pop_drop_and_list() {
    let apply = Cli::try_parse_from(["git-snapshot", "apply"]).expect("apply");
    assert_eq!(apply.command, Command::Apply { stash: None });

    let apply_at = Cli::try_parse_from(["git-snapshot", "apply", "stash@{2}"]).expect("apply at");
    assert_eq!(
        apply_at.command,
        Command::Apply {
            stash: Some("stash@{2}".to_string()),
        }
    );

    let pop = Cli::try_parse_from(["git-snapshot", "pop", "stash@{1}"]).expect("pop");
    assert_eq!(
        pop.command,
        Command::Pop {
            stash: Some("stash@{1}".to_string()),
        }
    );

    let drop = Cli::try_parse_from(["git-snapshot", "drop"]).expect("drop");
    assert_eq!(drop.command, Command::Drop { stash: None });

    let list = Cli::try_parse_from(["git-snapshot", "list"]).expect("list");
    assert_eq!(list.command, Command::List);
}
