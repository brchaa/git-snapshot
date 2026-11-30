//! Entry point for `git-snapshot`, wiring CLI arguments to [`snapshot::SnapshotStore`].

mod cli;
mod error;
mod git;
mod snapshot;

use clap::Parser;
use snafu::ResultExt;

use crate::cli::{Cli, Command};
use crate::error::Result;
use crate::git::GitRepo;
use crate::snapshot::{ApplyOutcome, PopOutcome, SnapshotStore};

#[snafu::report]
fn main() -> Result<()> {
    let cli = Cli::parse();
    let cwd = std::env::current_dir()
        .with_whatever_context(|_| "failed to read current working directory")?;
    let repo = GitRepo::discover(&cwd)?;
    let store = SnapshotStore::new(repo);

    match cli.command {
        Command::Save(args) => {
            let created = store.create(args.into_snapshot_kind())?;
            println!(
                "Created snapshot {} ({})",
                created.stash,
                created.oid.short()
            );
        }
        Command::Apply { stash } => match store.apply(stash.as_deref())? {
            ApplyOutcome::Applied { stash, oid } => {
                println!("Applied snapshot {stash} ({})", oid.short());
            }
            ApplyOutcome::AppliedWithoutIndex { stash, oid } => {
                eprintln!(
                    "Warning: could not restore index state for {stash}; applied changes to worktree only"
                );
                println!("Applied snapshot {stash} ({}) (without index)", oid.short());
            }
        },
        Command::Pop { stash } => match store.pop(stash.as_deref())? {
            PopOutcome::Popped { stash, oid } => {
                println!("Popped snapshot {stash} ({})", oid.short());
            }
            PopOutcome::AppliedEntryKept { stash, oid } => {
                eprintln!(
                    "Warning: applied {stash} but its reflog entry no longer names the applied snapshot; the entry was kept"
                );
                println!("Applied snapshot {stash} ({}) (entry kept)", oid.short());
            }
            PopOutcome::AppliedWithoutIndexKept { stash, oid } => {
                eprintln!(
                    "Warning: could not restore index state for {stash}; applied to worktree only and kept snapshot"
                );
                println!(
                    "Applied snapshot {stash} ({}) without index (snapshot kept)",
                    oid.short()
                );
            }
        },
        Command::Drop { stash } => {
            let dropped = store.drop(stash.as_deref())?;
            println!(
                "Dropped snapshot {} ({})",
                dropped.stash,
                dropped.oid.short()
            );
        }
        Command::List => {
            let entries = store.list()?;
            if let Some(stash_width) = entries.iter().map(|e| e.stash.selector().len()).max() {
                for entry in entries {
                    println!(
                        "{:<width$}  {}  {}  {}",
                        entry.stash,
                        entry.oid.short(),
                        entry.relative_date,
                        entry.subject,
                        width = stash_width
                    );
                }
            }
        }
    }

    Ok(())
}
