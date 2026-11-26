//! CLI argument definitions and conversion to snapshot domain kinds.

use clap::{Args, Parser, Subcommand};

use crate::git::UntrackedMode;
use crate::snapshot::SnapshotKind;

/// Magit-style non-destructive Git snapshots stored in the `refs/stash` reflog.
#[derive(Debug, Parser)]
#[command(
    name = "git-snapshot",
    about = "Magit-style non-destructive Git snapshots stored in the refs/stash reflog"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

/// Encapsulated options for `git-snapshot save`, hiding mutually exclusive raw scope flags.
#[derive(Debug, Args, PartialEq, Eq)]
pub struct SaveArgs {
    /// Snapshot both staged (index) and unstaged (worktree) changes (default).
    #[arg(long, group = "scope")]
    both: bool,

    /// Snapshot only staged (index) changes.
    #[arg(long, group = "scope", conflicts_with = "untracked")]
    index: bool,

    /// Snapshot only unstaged (worktree) changes.
    #[arg(long, group = "scope")]
    worktree: bool,

    /// Also snapshot untracked, non-ignored files.
    #[arg(short = 'u', long, group = "untracked")]
    include_untracked: bool,

    /// Also snapshot untracked and ignored files.
    #[arg(short = 'a', long, group = "untracked")]
    all: bool,
}

impl SaveArgs {
    /// Normalizes CLI flags into a validated domain [`SnapshotKind`].
    pub fn into_snapshot_kind(self) -> SnapshotKind {
        let untracked = if self.all {
            UntrackedMode::All
        } else if self.include_untracked {
            UntrackedMode::Normal
        } else {
            UntrackedMode::Excluded
        };

        if self.index {
            SnapshotKind::Index
        } else if self.worktree {
            SnapshotKind::Worktree { untracked }
        } else {
            SnapshotKind::Both { untracked }
        }
    }
}

/// Supported subcommands mirroring Magit snapshot and stash operations.
#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum Command {
    /// Create a non-destructive snapshot at the tip of the `refs/stash` reflog.
    Save(SaveArgs),

    /// Apply a snapshot without removing it (newest if omitted).
    Apply {
        /// Reflog selector such as `stash@{0}` (newest if omitted).
        stash: Option<String>,
    },

    /// Apply a snapshot and drop its reflog entry when index state was restored cleanly.
    ///
    /// Deletion is best-effort like `git stash pop`; use `apply` to never delete an entry.
    /// Newest entry when the selector is omitted.
    Pop {
        /// Reflog selector such as `stash@{0}` (newest if omitted).
        stash: Option<String>,
    },

    /// Drop a snapshot reflog entry (newest if omitted).
    ///
    /// Avoid concurrent stash mutations through Git, Magit, or linked worktrees while dropping.
    Drop {
        /// Reflog selector such as `stash@{0}` (newest if omitted).
        stash: Option<String>,
    },

    /// List snapshot entries in the `refs/stash` reflog, newest first.
    List,
}

#[cfg(test)]
mod test;
