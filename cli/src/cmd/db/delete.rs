//! `progenes db delete`: delete the Neon branch of the current git branch.
//!
//! Refused on a production branch (`main`, the default branch) and on a Neon
//! branch that is default, protected or named `main`. The branch is looked
//! up by name, then deleted **by ID** (retried while the project is locked).

use serde::Serialize;

use super::sync::progress;
use super::{
    ActionArgs, CurrentBranch, Failure, KindExt as _, current_branch, finish, require_project,
};
use crate::cmd::{Context, Status};
use crate::execute::neon_retry::{Sleeper, delete_neon_branch};
use crate::sys::neon::{Neon, NeonBranch, neon_branch_name};

pub const HELP: &str = "\
Examples:
  progenes db delete --dry-run --json   # which branch (name and ID) would be deleted
  progenes db delete                    # delete it (no prompt)
  progenes db delete --json             # {\"dry_run\", \"git_branch\", \"neon_branch\", \"branch\", \"deleted\"}

Refused on main and the default branch. A missing Neon branch is an error.
Exit codes: 0 done, 1 error or refusal, 2 invalid usage
(with --json: {\"error\": {\"kind\": \"refused\"|\"not_found\"|...}} on stdout). See cli/AGENTS.md.";

/// `db delete --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeleteReport {
    pub dry_run: bool,
    pub git_branch: String,
    pub neon_branch: String,
    /// The branch deleted (or to delete), as listed before the deletion.
    pub branch: NeonBranch,
    /// `false` in a dry run.
    pub deleted: bool,
}

/// Runs `db delete`.
///
/// # Errors
///
/// Without `--json`: missing project, refusal, missing branch, git or Neon failure.
pub fn run(args: ActionArgs, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    let result = delete(ctx, args.dry_run, &std::thread::sleep);
    finish(
        ctx,
        args.json,
        result,
        |r, ctx| {
            if r.dry_run {
                writeln!(
                    ctx.out,
                    "Dry run: nothing was changed.\nWould delete Neon branch {} ({})",
                    r.neon_branch, r.branch.id
                )?;
            } else {
                writeln!(
                    ctx.out,
                    "✓ Deleted Neon branch: {} ({})",
                    r.neon_branch, r.branch.id
                )?;
            }
            Ok(())
        },
        |_| Status::Success,
    )
}

/// The deletion.
///
/// # Errors
///
/// A tagged [`Failure`]; `not_found` when the Neon branch does not exist.
pub fn delete(
    ctx: &mut Context<'_>,
    dry_run: bool,
    sleep: &Sleeper<'_>,
) -> Result<DeleteReport, Failure> {
    let project = require_project(ctx)?;
    let current = current_branch(ctx)?;
    let (name, found) = target(ctx, &project, &current)?;
    let Some(branch) = found else {
        return Err(Failure::new(
            "not_found",
            format!("Neon branch {name} does not exist (nothing to delete)"),
        ));
    };
    if !dry_run {
        delete_by_id(ctx, &project, &branch, sleep)?;
    }
    Ok(DeleteReport {
        dry_run,
        git_branch: current.name,
        neon_branch: name,
        branch,
        deleted: !dry_run,
    })
}

/// The Neon branch name of `current` and the branch when it exists, after
/// the refusals shared by `delete` and `reset`.
///
/// # Errors
///
/// `refused` on a production git branch or an undeletable Neon branch;
/// `neon` when the list cannot be read.
pub fn target(
    ctx: &Context<'_>,
    project: &str,
    current: &CurrentBranch,
) -> Result<(String, Option<NeonBranch>), Failure> {
    if current.production {
        return Err(Failure::new(
            "refused",
            format!(
                "refusing to touch the database of {}: it is the production branch \
                 (main or the default branch), its database comes from Vercel",
                current.name
            ),
        ));
    }
    let name = neon_branch_name(&ctx.config.db_branch_prefix, &current.name);
    let found = Neon::new(ctx.runner)
        .find_by_name(project, &name)
        .kind("neon")?;
    if let Some(branch) = &found
        && !branch.is_deletable()
    {
        return Err(Failure::new(
            "refused",
            format!(
                "refusing to delete Neon branch {name} ({}): it is the default or a protected branch",
                branch.id
            ),
        ));
    }
    Ok((name, found))
}

/// Deletes `branch` by ID, with progress on stderr.
///
/// # Errors
///
/// `neon` when the deletion fails.
pub fn delete_by_id(
    ctx: &mut Context<'_>,
    project: &str,
    branch: &NeonBranch,
    sleep: &Sleeper<'_>,
) -> Result<(), Failure> {
    progress(
        ctx,
        &format!("Deleting Neon branch {} ({})…", branch.name, branch.id),
    )?;
    let neon = Neon::new(ctx.runner);
    let err = &mut *ctx.err;
    delete_neon_branch(&neon, project, &branch.id, sleep, &mut |retry| {
        // Progress only: a failed write must not stop the deletion.
        let _ = writeln!(
            err,
            "Neon project locked, retrying ({}/{}) in {}s…",
            retry.attempt,
            retry.max,
            retry.delay.as_secs()
        );
    })
    .kind("neon")
}
