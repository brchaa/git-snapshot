//! Snapshot domain values and use-case orchestration following Magit conventions.

use std::fmt;

use snafu::ensure;

use crate::error::{
    GitCommandFailedSnafu, InvalidStashRefSnafu, NoSnapshotsSnafu, NothingToSnapshotSnafu, Result,
    StashNotFoundSnafu, UnmergedIndexSnafu,
};
use crate::git::{GitRepo, Oid, UntrackedMode};

/// Tracked scope and untracked-file policy for creating a snapshot.
///
/// Matches Magit's `magit-snapshot-both`, `magit-snapshot-index`, and
/// `magit-snapshot-worktree`, where `index` strictly excludes untracked files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotKind {
    Both { untracked: UntrackedMode },
    Index,
    Worktree { untracked: UntrackedMode },
}

impl SnapshotKind {
    /// Returns the untracked-file policy this kind captures.
    pub fn untracked(self) -> UntrackedMode {
        match self {
            Self::Both { untracked } | Self::Worktree { untracked } => untracked,
            Self::Index => UntrackedMode::Excluded,
        }
    }

    /// Returns whether tracked worktree changes are captured.
    pub fn includes_worktree(self) -> bool {
        matches!(self, Self::Both { .. } | Self::Worktree { .. })
    }
}

/// Position of an entry in the `refs/stash` reflog, written `stash@{N}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StashRef(usize);

impl StashRef {
    /// Entry created by the most recent store.
    pub const LATEST: Self = Self(0);

    /// Parses `stash@{N}`, `refs/stash@{N}`, or a bare decimal index.
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        let digits = match raw
            .strip_prefix("stash@{")
            .or_else(|| raw.strip_prefix("refs/stash@{"))
        {
            Some(rest) => rest.strip_suffix('}'),
            None => Some(raw),
        };
        digits
            .and_then(|digits| digits.parse().ok())
            .map(Self)
            .ok_or_else(|| {
                InvalidStashRefSnafu {
                    target: raw.to_string(),
                }
                .build()
            })
    }

    /// Returns the position of this entry within the reflog.
    pub(crate) fn index(self) -> usize {
        self.0
    }

    /// Returns the Git reflog selector naming this entry (`stash@{N}`).
    pub fn selector(self) -> String {
        format!("stash@{{{}}}", self.0)
    }
}

impl fmt::Display for StashRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.selector())
    }
}

/// Result of creating a snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedSnapshot {
    pub stash: StashRef,
    pub oid: Oid,
}

/// Summary entry returned when listing snapshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotSummary {
    pub stash: StashRef,
    pub oid: Oid,
    pub relative_date: String,
    pub subject: String,
}

/// Outcome of applying a snapshot using Magit's `--index` fallback policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied { stash: StashRef, oid: Oid },
    AppliedWithoutIndex { stash: StashRef, oid: Oid },
}

/// Outcome of popping a snapshot using Magit's preservation-on-fallback policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopOutcome {
    Popped { stash: StashRef, oid: Oid },
    AppliedWithoutIndexKept { stash: StashRef, oid: Oid },
    AppliedEntryKept { stash: StashRef, oid: Oid },
}

/// Result of dropping a snapshot reflog entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedSnapshot {
    pub stash: StashRef,
    pub oid: Oid,
}

/// Actor orchestrating non-destructive snapshot creation, application, popping, dropping, and listing.
#[derive(Debug, Clone)]
pub(crate) struct SnapshotStore {
    repo: GitRepo,
}

impl SnapshotStore {
    /// Creates a store backed by `repo`.
    pub(crate) fn new(repo: GitRepo) -> Self {
        Self { repo }
    }

    /// Creates a non-destructive stash-shaped snapshot at the tip of the `refs/stash` reflog.
    pub(crate) fn create(&self, kind: SnapshotKind) -> Result<CreatedSnapshot> {
        ensure!(!self.repo.has_unmerged_entries()?, UnmergedIndexSnafu);

        let head = self.repo.head_commit()?;
        let head_tree = self.repo.commit_tree_oid(head.as_str())?;
        let branch_label = self
            .repo
            .current_branch()?
            .unwrap_or_else(|| "(no branch)".to_string());
        let summary = format!("{branch_label}: {}", self.repo.head_summary()?);

        let trees = self
            .repo
            .capture_trees(kind.includes_worktree(), kind.untracked())?;

        let base_tree = match kind {
            SnapshotKind::Both { .. } | SnapshotKind::Index => &head_tree,
            SnapshotKind::Worktree { .. } => &trees.index,
        };
        let index_tree = &trees.index;
        let worktree_tree = match kind {
            SnapshotKind::Index => &trees.index,
            SnapshotKind::Both { .. } | SnapshotKind::Worktree { .. } => {
                trees.worktree.as_ref().unwrap_or(&trees.index)
            }
        };

        ensure!(
            base_tree != index_tree || index_tree != worktree_tree || trees.untracked.is_some(),
            NothingToSnapshotSnafu
        );

        let base_commit = match kind {
            SnapshotKind::Both { .. } | SnapshotKind::Index => head,
            SnapshotKind::Worktree { .. } => {
                self.repo
                    .commit_tree(&trees.index, &[&head], "pre-stash index")?
            }
        };

        let index_commit =
            self.repo
                .commit_tree(index_tree, &[&base_commit], &format!("index on {summary}"))?;

        let untracked_commit = match &trees.untracked {
            Some(tree) => Some(self.repo.commit_tree(
                tree,
                &[],
                &format!("untracked files on {summary}"),
            )?),
            None => None,
        };

        let mut parents = vec![&base_commit, &index_commit];
        if let Some(untracked) = &untracked_commit {
            parents.push(untracked);
        }

        let message = format!("WIP on {summary}");
        let oid = self.repo.commit_tree(worktree_tree, &parents, &message)?;
        self.repo.store_stash(&oid, &message)?;

        Ok(CreatedSnapshot {
            stash: StashRef::LATEST,
            oid,
        })
    }

    /// Applies the target (or newest) snapshot, falling back to worktree-only if `--index` conflicts.
    pub(crate) fn apply(&self, target: Option<&str>) -> Result<ApplyOutcome> {
        let (stash, oid) = self.resolve_target(target)?;
        let first = self.repo.stash_apply(&oid, true)?;

        if first.status.success() {
            return Ok(ApplyOutcome::Applied { stash, oid });
        }

        if self.repo.stash_has_index_changes(&oid)? && !self.repo.has_unmerged_entries()? {
            let fallback = self.repo.stash_apply(&oid, false)?;
            if fallback.status.success() {
                return Ok(ApplyOutcome::AppliedWithoutIndex { stash, oid });
            }
            return GitCommandFailedSnafu {
                command: format!("stash apply {oid}"),
                stderr: fallback.error_text(),
            }
            .fail();
        }

        GitCommandFailedSnafu {
            command: format!("stash apply --index {oid}"),
            stderr: first.error_text(),
        }
        .fail()
    }

    /// Applies the target (or newest) snapshot and drops its reflog entry only if index restoration succeeded.
    ///
    /// Deletion is best-effort like `git stash pop`: a concurrent writer that shifts the reflog
    /// slot between the guard and the delete can still move the target. Use `apply` to guarantee
    /// that no entry is deleted.
    pub(crate) fn pop(&self, target: Option<&str>) -> Result<PopOutcome> {
        match self.apply(target)? {
            ApplyOutcome::Applied { stash, oid } => {
                if self.repo.drop_stash(&stash.selector(), &oid)? {
                    Ok(PopOutcome::Popped { stash, oid })
                } else {
                    Ok(PopOutcome::AppliedEntryKept { stash, oid })
                }
            }
            ApplyOutcome::AppliedWithoutIndex { stash, oid } => {
                Ok(PopOutcome::AppliedWithoutIndexKept { stash, oid })
            }
        }
    }

    /// Drops the target (or newest) snapshot reflog entry.
    pub(crate) fn drop(&self, target: Option<&str>) -> Result<DroppedSnapshot> {
        let (stash, oid) = self.resolve_target(target)?;
        ensure!(
            self.repo.drop_stash(&stash.selector(), &oid)?,
            StashNotFoundSnafu {
                index: stash.index()
            }
        );
        Ok(DroppedSnapshot { stash, oid })
    }

    /// Lists all snapshots in the `refs/stash` reflog, newest first.
    pub(crate) fn list(&self) -> Result<Vec<SnapshotSummary>> {
        let summaries = self
            .repo
            .list_stashes()?
            .into_iter()
            .map(|entry| SnapshotSummary {
                stash: StashRef(entry.index),
                oid: entry.oid,
                relative_date: entry.relative_date,
                subject: entry.subject,
            })
            .collect();
        Ok(summaries)
    }

    /// Resolves a selector against the reflog itself, never against Git's revision parser.
    fn resolve_target(&self, target: Option<&str>) -> Result<(StashRef, Oid)> {
        let entries = self.list()?;
        let entry = match target {
            Some(raw) => {
                let stash = StashRef::parse(raw)?;
                entries
                    .into_iter()
                    .find(|entry| entry.stash == stash)
                    .ok_or_else(|| {
                        StashNotFoundSnafu {
                            index: stash.index(),
                        }
                        .build()
                    })?
            }
            None => entries
                .into_iter()
                .next()
                .ok_or_else(|| NoSnapshotsSnafu.build())?,
        };
        Ok((entry.stash, entry.oid))
    }
}

#[cfg(test)]
mod test;
