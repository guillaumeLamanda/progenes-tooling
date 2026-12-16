//! `progenes db status`: the database of the current git branch.

use serde::Serialize;

use super::sync::Source;
use super::{Failure, KindExt as _, current_branch, finish, require_project};
use crate::cmd::{Context, ListFormat, Status};
use crate::sys::neon::{Neon, NeonBranch, neon_branch_name};

pub const HELP: &str = "\
Examples:
  progenes db status          # git branch, Neon branch, exists or not
  progenes db status --json   # {\"git_branch\", \"production\", \"source\", \"neon_branch\", \"exists\", \"branch\"}

On main the database is Vercel production (\"source\": \"vercel\"); any other branch,
the default branch included, has a Neon branch.
Read-only. Exit codes: 0, 1 on error, 2 invalid usage (with --json: {\"error\": {...}} on stdout).
See skills/progenes/references/cli-contract.md.";

/// `db status --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusReport {
    pub git_branch: String,
    /// On `main` only: Vercel's database (`source` is `vercel`).
    pub production: bool,
    pub source: Source,
    /// Expected Neon branch name; `None` on `main`.
    pub neon_branch: Option<String>,
    /// Whether that Neon branch exists; `None` on `main`.
    pub exists: Option<bool>,
    /// The Neon branch when it exists.
    pub branch: Option<NeonBranch>,
}

/// Runs `db status`.
///
/// # Errors
///
/// Without `--json`: missing project, git or Neon failure.
pub fn run(opts: &ListFormat, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    let result = status(ctx);
    finish(
        ctx,
        opts.json,
        result,
        |r, ctx| {
            ctx.out.write_all(human_text(r).as_bytes())?;
            Ok(())
        },
        |_| Status::Success,
    )
}

/// Builds the report.
///
/// # Errors
///
/// A tagged [`Failure`].
pub fn status(ctx: &Context<'_>) -> Result<StatusReport, Failure> {
    let project = require_project(ctx)?;
    let current = current_branch(ctx)?;
    if current.uses_vercel_env() {
        return Ok(StatusReport {
            git_branch: current.name,
            production: true,
            source: Source::Vercel,
            neon_branch: None,
            exists: None,
            branch: None,
        });
    }
    let name = neon_branch_name(&ctx.config.db_branch_prefix, &current.name);
    let branch = Neon::new(ctx.runner)
        .find_by_name(&project, &name)
        .kind("neon")?;
    Ok(StatusReport {
        git_branch: current.name,
        production: false,
        source: Source::Neon,
        neon_branch: Some(name),
        exists: Some(branch.is_some()),
        branch,
    })
}

/// The text output (bash parity, plus the branch ID and state).
#[must_use]
pub fn human_text(r: &StatusReport) -> String {
    let git = format!("Git branch: {}\n", r.git_branch);
    match (&r.neon_branch, &r.branch) {
        (None, _) => format!("{git}Database: Vercel production (from vc env)\n"),
        (Some(name), Some(b)) => format!(
            "{git}Neon branch: {name}\nStatus: exists ({}, {})\n",
            b.id, b.state
        ),
        (Some(name), None) => format!("{git}Neon branch: {name}\nStatus: not created yet\n"),
    }
}
