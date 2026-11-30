//! Domain error types for `git-snapshot`.

use snafu::Snafu;

/// Crate-wide result type backed by [`enum@Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Domain and infrastructure errors surfaced by snapshot operations.
#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    /// Current directory is not inside a Git worktree.
    #[snafu(display("not inside a git worktree"))]
    NotAGitWorktree,

    /// Repository HEAD does not yet point to any commit.
    #[snafu(display("cannot create snapshot: HEAD does not point to a commit yet"))]
    UnbornHead,

    /// Repository index contains unresolved merge conflicts.
    #[snafu(display("cannot create snapshot while the index contains unmerged entries"))]
    UnmergedIndex,

    /// Stash target is not a `refs/stash` reflog selector.
    #[snafu(display("invalid stash reference '{target}' (expected stash@{{N}})"))]
    InvalidStashRef { target: String },

    /// Requested `refs/stash` reflog entry does not exist.
    #[snafu(display("stash 'stash@{{{index}}}' not found"))]
    StashNotFound { index: usize },

    /// `refs/stash` holds no reflog entries.
    #[snafu(display("no snapshots found in refs/stash"))]
    NoSnapshots,

    /// Target scope contains no changes relative to its baseline.
    #[snafu(display("no changes to snapshot"))]
    NothingToSnapshot,

    /// Invocation of an underlying `git` subprocess failed.
    #[snafu(display("git {command} failed: {stderr}"))]
    GitCommandFailed { command: String, stderr: String },

    /// Ad-hoc contextual error fallback.
    #[snafu(whatever, display("{message}"))]
    Whatever {
        message: String,
        #[snafu(source(from(Box<dyn std::error::Error + Send + Sync>, Some)))]
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },
}
