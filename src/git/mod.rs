//! Git repository actor, RAII temporary index handle, and plumbing wrappers.

use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use snafu::ResultExt;

use crate::error::{GitCommandFailedSnafu, NotAGitWorktreeSnafu, Result, UnbornHeadSnafu};

/// Ref whose reflog holds every snapshot, matching `git stash` and Magit's Stashes section.
pub(crate) const STASH_REF: &str = "refs/stash";

/// Git object identifier (commit or tree hash) returned by Git commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Oid(String);

impl Oid {
    fn new(raw: impl Into<String>) -> Self {
        Self(raw.into().trim().to_string())
    }

    /// Returns the full object identifier string.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the abbreviated 7-character object identifier prefix.
    pub(crate) fn short(&self) -> &str {
        &self.0[..self.0.len().min(7)]
    }
}

impl fmt::Display for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// RAII handle owning a temporary directory for isolated `GIT_INDEX_FILE` paths.
///
/// Paths returned by this handle do not pre-exist on disk because Git rejects
/// empty 0-byte index files.
struct TempIndexWorkspace {
    dir: tempfile::TempDir,
}

impl TempIndexWorkspace {
    fn new() -> Result<Self> {
        let dir = tempfile::TempDir::new()
            .with_whatever_context(|_| "failed to create temporary index directory")?;
        Ok(Self { dir })
    }

    fn worktree_index_path(&self) -> PathBuf {
        self.dir.path().join("worktree.index")
    }

    fn untracked_index_path(&self) -> PathBuf {
        self.dir.path().join("untracked.index")
    }
}

/// Untracked-file capture policy applied to `git ls-files --others`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UntrackedMode {
    /// Capture no untracked files.
    Excluded,
    /// Capture untracked files that are not ignored (`--exclude-standard`).
    Normal,
    /// Capture untracked and ignored files, matching `git stash --all`.
    All,
}

/// Captured tree object IDs representing current index, worktree, and untracked state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapturedTrees {
    pub(crate) index: Oid,
    pub(crate) worktree: Option<Oid>,
    pub(crate) untracked: Option<Oid>,
}

/// One entry read from the `refs/stash` reflog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StashEntry {
    pub(crate) index: usize,
    pub(crate) oid: Oid,
    pub(crate) relative_date: String,
    pub(crate) subject: String,
}

/// Raw result of running a `git` subprocess.
pub(crate) struct GitOutput {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

impl GitOutput {
    /// Extracts diagnostic output from stderr and stdout.
    pub(crate) fn error_text(&self) -> String {
        let stderr = String::from_utf8_lossy(&self.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&self.stdout).trim().to_string();
        match (stderr.is_empty(), stdout.is_empty()) {
            (false, true) => stderr,
            (true, false) => stdout,
            (false, false) => format!("{stderr}\n{stdout}"),
            (true, true) => String::new(),
        }
    }
}

/// Actor encapsulating repository root resolution and `git` plumbing invocations.
#[derive(Debug, Clone)]
pub(crate) struct GitRepo {
    root: PathBuf,
    index_override: Option<PathBuf>,
}

impl GitRepo {
    /// Discovers the enclosing Git worktree root starting from `cwd`.
    pub(crate) fn discover(cwd: &Path) -> Result<Self> {
        let inside = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(["rev-parse", "--is-inside-work-tree"])
            .stdin(Stdio::null())
            .output()
            .with_whatever_context(|_| "failed to invoke git rev-parse")?;

        if !inside.status.success() || String::from_utf8_lossy(&inside.stdout).trim() != "true" {
            return NotAGitWorktreeSnafu.fail();
        }

        let toplevel = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(["rev-parse", "--show-toplevel"])
            .stdin(Stdio::null())
            .output()
            .with_whatever_context(|_| "failed to resolve git worktree root")?;

        if !toplevel.status.success() {
            return GitCommandFailedSnafu {
                command: "rev-parse --show-toplevel".to_string(),
                stderr: String::from_utf8_lossy(&toplevel.stderr).trim().to_string(),
            }
            .fail();
        }

        let root = PathBuf::from(String::from_utf8_lossy(&toplevel.stdout).trim());
        let index_override = std::env::var_os("GIT_INDEX_FILE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .map(|path| {
                if path.is_absolute() {
                    path
                } else {
                    cwd.join(path)
                }
            });

        Ok(Self {
            root,
            index_override,
        })
    }

    /// Resolves `HEAD^{commit}`, returning [`crate::error::Error::UnbornHead`] if unborn.
    pub(crate) fn head_commit(&self) -> Result<Oid> {
        let out = self.run(
            &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
            None,
            None,
        )?;
        if !out.status.success() {
            return UnbornHeadSnafu.fail();
        }
        Ok(Oid::new(String::from_utf8_lossy(&out.stdout)))
    }

    /// Resolves the tree object ID associated with `rev`.
    pub(crate) fn commit_tree_oid(&self, rev: &str) -> Result<Oid> {
        let target = format!("{rev}^{{tree}}");
        let raw = self.run_stdout_trimmed(&["rev-parse", "--verify", &target], None)?;
        Ok(Oid::new(raw))
    }

    /// Returns `<abbreviated-hash> <subject>` for `HEAD`, the summary Magit embeds in snapshot messages.
    pub(crate) fn head_summary(&self) -> Result<String> {
        self.run_stdout_trimmed(&["log", "-1", "--format=%h %s", "HEAD", "--"], None)
    }

    /// Returns the checked-out short branch name, or `None` when `HEAD` is detached.
    pub(crate) fn current_branch(&self) -> Result<Option<String>> {
        let out = self.run(&["symbolic-ref", "--short", "-q", "HEAD"], None, None)?;
        if !out.status.success() {
            return Ok(None);
        }
        let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if branch.is_empty() {
            Ok(None)
        } else {
            Ok(Some(branch))
        }
    }

    /// Reports whether the active index contains unmerged conflict stages.
    pub(crate) fn has_unmerged_entries(&self) -> Result<bool> {
        let out = self.run_checked(&["ls-files", "--unmerged", "-z"], None, None)?;
        Ok(!out.is_empty())
    }

    /// Captures index, optional tracked-worktree, and optional untracked trees without altering repository state.
    pub(crate) fn capture_trees(
        &self,
        include_worktree: bool,
        untracked: UntrackedMode,
    ) -> Result<CapturedTrees> {
        let index = self.write_index_tree()?;
        if !include_worktree && untracked == UntrackedMode::Excluded {
            return Ok(CapturedTrees {
                index,
                worktree: None,
                untracked: None,
            });
        }

        let workspace = TempIndexWorkspace::new()?;
        let worktree = if include_worktree {
            Some(self.write_worktree_tree(&workspace, &index)?)
        } else {
            None
        };
        let untracked_tree = self.write_untracked_tree(&workspace, untracked)?;

        Ok(CapturedTrees {
            index,
            worktree,
            untracked: untracked_tree,
        })
    }

    /// Creates a commit object directly from `tree`, `parents`, and `message`.
    ///
    /// Commit signing is disabled so snapshots never depend on signing keys, matching Magit.
    pub(crate) fn commit_tree(&self, tree: &Oid, parents: &[&Oid], message: &str) -> Result<Oid> {
        let mut args = vec!["-c", "commit.gpgsign=false", "commit-tree", tree.as_str()];
        for parent in parents {
            args.push("-p");
            args.push(parent.as_str());
        }
        args.push("-m");
        args.push(message);

        let raw = self.run_stdout_trimmed(&args, None)?;
        Ok(Oid::new(raw))
    }

    /// Resolves `rev` to a commit OID, returning `None` when it names no commit.
    pub(crate) fn resolve_commit(&self, rev: &str) -> Result<Option<Oid>> {
        let target = format!("{rev}^{{commit}}");
        let out = self.run(&["rev-parse", "--verify", "--quiet", &target], None, None)?;
        if !out.status.success() {
            return Ok(None);
        }
        Ok(Some(Oid::new(String::from_utf8_lossy(&out.stdout))))
    }

    /// Appends `oid` to the `refs/stash` reflog under `message`, matching `git stash` storage.
    pub(crate) fn store_stash(&self, oid: &Oid, message: &str) -> Result<()> {
        self.run_checked(
            &[
                "update-ref",
                "--create-reflog",
                "-m",
                message,
                STASH_REF,
                oid.as_str(),
            ],
            None,
            None,
        )?;
        Ok(())
    }

    /// Drops the `selector` reflog entry after confirming it still names `expected`.
    ///
    /// Returns `false` instead of deleting when the selector already names another entry.
    /// Git exposes no compare-and-delete for a single reflog entry, so a concurrent writer
    /// (Git or Magit, including from a linked worktree) that moves the slot between this
    /// confirmation and the delete can still shift the target.
    pub(crate) fn drop_stash(&self, selector: &str, expected: &Oid) -> Result<bool> {
        if self.resolve_commit(selector)?.as_ref() != Some(expected) {
            return Ok(false);
        }
        self.run_checked(&["stash", "drop", selector], None, None)?;
        Ok(true)
    }

    /// Lists `refs/stash` reflog entries newest first, or nothing when the ref is absent.
    pub(crate) fn list_stashes(&self) -> Result<Vec<StashEntry>> {
        if self.resolve_commit(STASH_REF)?.is_none() {
            return Ok(Vec::new());
        }

        let out = self.run_checked(
            &[
                "reflog",
                "show",
                "--format=%gd%x00%H%x00%cr%x00%gs",
                STASH_REF,
            ],
            None,
            None,
        )?;

        let mut entries = Vec::new();
        for line in out.split(|&byte| byte == b'\n') {
            if line.is_empty() {
                continue;
            }
            let mut fields = line.split(|&byte| byte == 0);
            let (Some(selector), Some(oid), Some(relative_date), Some(subject)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let Some(index) = parse_stash_index(selector) else {
                continue;
            };
            entries.push(StashEntry {
                index,
                oid: Oid::new(String::from_utf8_lossy(oid)),
                relative_date: String::from_utf8_lossy(relative_date).into_owned(),
                subject: String::from_utf8_lossy(subject).into_owned(),
            });
        }

        Ok(entries)
    }

    /// Executes `git stash apply` on `oid`, returning raw output for fallback inspection.
    pub(crate) fn stash_apply(&self, oid: &Oid, restore_index: bool) -> Result<GitOutput> {
        if restore_index {
            self.run(&["stash", "apply", "--index", oid.as_str()], None, None)
        } else {
            self.run(&["stash", "apply", oid.as_str()], None, None)
        }
    }

    /// Reports whether `oid` is a stash-like commit recording staged changes (`^1^{tree} != ^2^{tree}`).
    ///
    /// Returns `Ok(false)` when `^1` or `^2` does not exist so caller-facing errors from
    /// `git stash apply` are preserved on non-stash commits.
    pub(crate) fn stash_has_index_changes(&self, oid: &Oid) -> Result<bool> {
        let Some(base_tree) = self.try_tree_oid(&format!("{oid}^1"))? else {
            return Ok(false);
        };
        let Some(index_tree) = self.try_tree_oid(&format!("{oid}^2"))? else {
            return Ok(false);
        };
        Ok(base_tree != index_tree)
    }

    fn write_index_tree(&self) -> Result<Oid> {
        let raw = self.run_stdout_trimmed(&["write-tree"], None)?;
        Ok(Oid::new(raw))
    }

    fn write_worktree_tree(
        &self,
        workspace: &TempIndexWorkspace,
        fallback_tree: &Oid,
    ) -> Result<Oid> {
        let real_index = self.resolve_index_path()?;
        let temp_index = workspace.worktree_index_path();

        if real_index.exists() {
            std::fs::copy(&real_index, &temp_index).with_whatever_context(|_| {
                format!(
                    "failed to copy index {} to {}",
                    real_index.display(),
                    temp_index.display()
                )
            })?;
        } else {
            self.run_checked(
                &["read-tree", fallback_tree.as_str()],
                Some(&temp_index),
                None,
            )?;
        }

        self.run_checked(&["add", "-u"], Some(&temp_index), None)?;
        let raw = self.run_stdout_trimmed(&["write-tree"], Some(&temp_index))?;
        Ok(Oid::new(raw))
    }

    fn write_untracked_tree(
        &self,
        workspace: &TempIndexWorkspace,
        untracked: UntrackedMode,
    ) -> Result<Option<Oid>> {
        let files = self.untracked_paths(untracked)?;
        if files.is_empty() {
            return Ok(None);
        }

        let temp_index = workspace.untracked_index_path();
        self.run_checked(
            &["update-index", "--add", "-z", "--stdin"],
            Some(&temp_index),
            Some(&files),
        )?;
        let raw = self.run_stdout_trimmed(&["write-tree"], Some(&temp_index))?;
        Ok(Some(Oid::new(raw)))
    }

    /// Returns the NUL-separated untracked paths selected by `untracked`.
    fn untracked_paths(&self, untracked: UntrackedMode) -> Result<Vec<u8>> {
        match untracked {
            UntrackedMode::Excluded => Ok(Vec::new()),
            UntrackedMode::Normal => self.run_checked(
                &["ls-files", "--others", "--exclude-standard", "-z"],
                None,
                None,
            ),
            UntrackedMode::All => {
                let mut paths = self.run_checked(
                    &["ls-files", "--others", "--exclude-standard", "-z"],
                    None,
                    None,
                )?;
                paths.extend(self.run_checked(
                    &[
                        "ls-files",
                        "--others",
                        "--ignored",
                        "--exclude-standard",
                        "-z",
                    ],
                    None,
                    None,
                )?);
                Ok(paths)
            }
        }
    }

    fn try_tree_oid(&self, rev: &str) -> Result<Option<Oid>> {
        let target = format!("{rev}^{{tree}}");
        let out = self.run(&["rev-parse", "--verify", "--quiet", &target], None, None)?;
        if !out.status.success() {
            return Ok(None);
        }
        Ok(Some(Oid::new(String::from_utf8_lossy(&out.stdout))))
    }

    fn resolve_index_path(&self) -> Result<PathBuf> {
        if let Some(override_path) = &self.index_override {
            return Ok(override_path.clone());
        }
        let raw = self.run_stdout_trimmed(&["rev-parse", "--git-path", "index"], None)?;
        let path = PathBuf::from(raw);
        if path.is_absolute() {
            Ok(path)
        } else {
            Ok(self.root.join(path))
        }
    }

    fn run(
        &self,
        args: &[&str],
        env_index: Option<&Path>,
        stdin_bytes: Option<&[u8]>,
    ) -> Result<GitOutput> {
        let mut cmd = Command::new("git");
        cmd.args(args).current_dir(&self.root);

        if let Some(index_path) = env_index {
            cmd.env("GIT_INDEX_FILE", index_path);
        } else if let Some(index_path) = &self.index_override {
            cmd.env("GIT_INDEX_FILE", index_path);
        }

        if let Some(input) = stdin_bytes {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd
                .spawn()
                .with_whatever_context(|_| format!("failed to spawn git {}", args.join(" ")))?;
            if let Some(mut stdin) = child.stdin.take() {
                match stdin.write_all(input) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::BrokenPipe => {}
                    Err(err) => {
                        let _ = child.wait();
                        return Err(err).with_whatever_context(|_| {
                            format!("failed to write stdin to git {}", args.join(" "))
                        });
                    }
                }
            }
            let output = child
                .wait_with_output()
                .with_whatever_context(|_| format!("failed to wait for git {}", args.join(" ")))?;
            Ok(GitOutput {
                status: output.status,
                stdout: output.stdout,
                stderr: output.stderr,
            })
        } else {
            let output = cmd
                .stdin(Stdio::null())
                .output()
                .with_whatever_context(|_| format!("failed to execute git {}", args.join(" ")))?;
            Ok(GitOutput {
                status: output.status,
                stdout: output.stdout,
                stderr: output.stderr,
            })
        }
    }

    fn run_checked(
        &self,
        args: &[&str],
        env_index: Option<&Path>,
        stdin_bytes: Option<&[u8]>,
    ) -> Result<Vec<u8>> {
        let out = self.run(args, env_index, stdin_bytes)?;
        if !out.status.success() {
            return GitCommandFailedSnafu {
                command: args.join(" "),
                stderr: out.error_text(),
            }
            .fail();
        }
        Ok(out.stdout)
    }

    fn run_stdout_trimmed(&self, args: &[&str], env_index: Option<&Path>) -> Result<String> {
        let out = self.run_checked(args, env_index, None)?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }
}

/// Extracts `N` from a `stash@{N}` reflog selector, tolerating the unshortened ref form.
fn parse_stash_index(selector: &[u8]) -> Option<usize> {
    let raw = std::str::from_utf8(selector).ok()?;
    let digits = raw
        .strip_prefix("stash@{")
        .or_else(|| raw.strip_prefix("refs/stash@{"))?;
    digits.strip_suffix('}')?.parse().ok()
}

#[cfg(test)]
mod test;
