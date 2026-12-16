//! `progenes db reset`: delete the Neon branch of the current git branch if
//! it exists, then sync (which recreates it from the parent and rewrites the
//! env file). Same refusals as `db delete`; no `mise run` in between.

use std::fmt::Write as _;

use serde::Serialize;

use super::delete::{delete_by_id, target};
use super::sync::{self, SyncReport, progress};
use super::{ActionArgs, Failure, current_branch_to_change, finish, require_project};
use crate::cmd::{Context, Status};
use crate::execute::neon_retry::Sleeper;
use crate::sys::neon::NeonBranch;

pub const HELP: &str = "\
Examples:
  progenes db reset --dry-run --json   # what would be deleted and recreated
  progenes db reset                    # delete (if it exists) then sync, no prompt
  progenes db reset --json             # {\"dry_run\", \"git_branch\", \"deleted\", \"sync\": {...db sync report}}

Refused on main and the default branch. A missing Neon branch is simply created.
Exit codes: 0 done, 1 error or refusal, 2 invalid usage (with --json: {\"error\": {...}} on stdout).
See skills/progenes/references/cli-contract.md.";

/// `db reset --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResetReport {
    pub dry_run: bool,
    pub git_branch: String,
    /// The branch deleted (or to delete); `None` when it did not exist.
    pub deleted: Option<NeonBranch>,
    pub sync: SyncReport,
}

/// Runs `db reset`.
///
/// # Errors
///
/// Without `--json`: as `db delete` and `db sync`.
pub fn run(args: ActionArgs, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    let result = reset(ctx, args.dry_run, &std::thread::sleep);
    finish(
        ctx,
        args.json,
        result,
        |r, ctx| {
            let mut text = String::new();
            if r.dry_run {
                text.push_str("Dry run: nothing was changed.\n");
            }
            match (&r.deleted, r.dry_run) {
                (Some(b), true) => {
                    let _ = writeln!(text, "Would delete Neon branch {} ({})", b.name, b.id);
                }
                (Some(b), false) => {
                    let _ = writeln!(text, "✓ Deleted Neon branch: {} ({})", b.name, b.id);
                }
                (None, _) => {}
            }
            let sync_text = sync::human_text(&r.sync);
            text.push_str(
                sync_text
                    .strip_prefix("Dry run: nothing was changed.\n")
                    .unwrap_or(&sync_text),
            );
            ctx.out.write_all(text.as_bytes())?;
            Ok(())
        },
        |_| Status::Success,
    )
}

/// Delete (when present) then sync.
///
/// # Errors
///
/// A tagged [`Failure`]. A sync failure after a deletion says the branch
/// is already deleted.
pub fn reset(
    ctx: &mut Context<'_>,
    dry_run: bool,
    sleep: &Sleeper<'_>,
) -> Result<ResetReport, Failure> {
    let project = require_project(ctx)?;
    let current = current_branch_to_change(ctx)?;
    let (name, found) = target(ctx, &project, &current)?;
    match &found {
        Some(branch) if !dry_run => delete_by_id(ctx, &project, branch, sleep)?,
        Some(_) => {}
        None => progress(
            ctx,
            &format!("No Neon branch {name} yet, nothing to delete"),
        )?,
    }
    let synced = sync::sync(ctx, &project, &current, dry_run, found.is_some(), sleep);
    let sync = match (synced, &found) {
        (Ok(report), _) => report,
        (Err(failure), Some(branch)) if !dry_run => {
            return Err(Failure {
                error: failure.error.context(format!(
                    "Neon branch {} ({}) was deleted, but the sync failed; run `db sync` again",
                    branch.name, branch.id
                )),
                ..failure
            });
        }
        (Err(failure), _) => return Err(failure),
    };
    Ok(ResetReport {
        dry_run,
        git_branch: current.name,
        deleted: found,
        sync,
    })
}
