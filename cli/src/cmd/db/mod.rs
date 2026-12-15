//! `progenes db …`
//!
//! `sync`, `status`, `list`, `delete` and `reset` work on the Neon branch of
//! the current git branch and never prompt. With `--json` they print exactly
//! one JSON object on stdout, an error included (`{"error": {"kind",
//! "message"}}`, see [`crate::cmd::outcome`]); progress and human messages go
//! to stderr.

pub mod agent;
pub mod cleanup;
pub mod delete;
pub mod list;
pub mod plan;
pub mod reset;
pub mod screen;
pub mod status;
pub mod sync;

use anyhow::Context as _;
use clap::{ArgGroup, Args, Subcommand};

use super::{ConfirmArgs, Context, ListFormat, ListOrDryRun, Status};
pub use crate::cmd::outcome::{Failure, KindExt, finish};
use crate::model::default_branch;
use crate::output::write_warnings;
use crate::sys::git::Git;

#[derive(Debug, Subcommand)]
pub enum DbCommand {
    /// Create or reuse the Neon branch for the current git branch and write its URLs
    #[command(after_long_help = sync::HELP)]
    Sync(ActionArgs),
    /// Show the Neon branch linked to the current git branch
    #[command(after_long_help = status::HELP)]
    Status(ListFormat),
    /// List Neon branches
    #[command(after_long_help = list::HELP)]
    List(ListFormat),
    /// Delete the Neon branch of the current git branch
    #[command(after_long_help = delete::HELP)]
    Delete(ActionArgs),
    /// Delete then recreate the Neon branch of the current git branch
    #[command(after_long_help = reset::HELP)]
    Reset(ActionArgs),
    /// Delete Neon branches, highlighting orphans
    #[command(after_long_help = cleanup::HELP)]
    Cleanup(CleanupArgs),
}

impl DbCommand {
    /// Whether `--json` was given.
    #[must_use]
    pub fn json(&self) -> bool {
        match self {
            Self::Sync(args) | Self::Delete(args) | Self::Reset(args) => args.json,
            Self::Status(opts) | Self::List(opts) => opts.json,
            Self::Cleanup(args) => args.output.json,
        }
    }
}

/// Options of `db cleanup`.
#[derive(Debug, Default, Args)]
#[command(group(ArgGroup::new("selection").multiple(true)))]
pub struct CleanupArgs {
    #[command(flatten)]
    pub output: ListOrDryRun,
    /// Neon branches to delete without the TUI, by ID (`br-…`; names are not accepted)
    #[arg(long, value_name = "NEON_ID", num_args = 1.., group = "selection")]
    pub select: Vec<String>,
    /// Add every orphan branch to the selection (like `o` in the TUI)
    #[arg(long, group = "selection")]
    pub orphans: bool,
    /// Add every archived branch to the selection (like `A` in the TUI)
    #[arg(long, group = "selection")]
    pub archived: bool,
    #[command(flatten)]
    pub confirmation: ConfirmArgs,
}

/// Flags of the non-interactive commands that change something.
#[derive(Debug, Default, Clone, Copy, Args)]
pub struct ActionArgs {
    /// Show what would be done without changing anything
    #[arg(long)]
    pub dry_run: bool,
    /// Print the report (or the error) as one JSON object on stdout
    #[arg(long)]
    pub json: bool,
}

/// Runs a `db` subcommand.
///
/// # Errors
///
/// Returns the handler's error (never under `--json`: the error is printed
/// as JSON and the status is [`Status::Failed`]).
pub fn run(command: &DbCommand, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    match command {
        DbCommand::Sync(args) => sync::run(*args, ctx),
        DbCommand::Status(opts) => status::run(opts, ctx),
        DbCommand::List(opts) => list::run(opts, ctx),
        DbCommand::Delete(args) => delete::run(*args, ctx),
        DbCommand::Reset(args) => reset::run(*args, ctx),
        DbCommand::Cleanup(args) => cleanup::run(args, ctx),
    }
}

/// The checked-out git branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentBranch {
    pub name: String,
    /// Whether it is the repository's default branch
    /// ([`crate::model::default_branch`]: GitHub, else `origin/HEAD`). Only
    /// looked up by [`current_branch_to_change`] (`delete`, `reset`), and
    /// never on `main`: always `false` from [`current_branch`] (`sync`,
    /// `status`), which only need the name.
    pub is_default: bool,
}

impl CurrentBranch {
    /// Its database is Vercel production (`vc env pull`), never a Neon
    /// preview branch: only on the git branch named exactly `main` (bash
    /// parity). Another default branch gets a Neon branch like any other.
    #[must_use]
    pub fn uses_vercel_env(&self) -> bool {
        self.name == "main"
    }

    /// `db delete` and `db reset` refuse it: `main` or the default branch.
    #[must_use]
    pub fn refuses_db_changes(&self) -> bool {
        self.uses_vercel_env() || self.is_default
    }
}

/// Reads the current branch of the repository at `ctx.cwd`, without looking
/// up the default branch (no `gh` call): `is_default` is `false`.
///
/// # Errors
///
/// `git` when git fails (not a repository…), `detached_head` without a branch.
pub fn current_branch(ctx: &Context<'_>) -> Result<CurrentBranch, Failure> {
    let git = Git::new(ctx.runner, &ctx.cwd);
    let name = git
        .current_branch(&ctx.cwd)
        .context("cannot read the current git branch")
        .kind("git")?
        .ok_or_else(|| {
            Failure::new(
                "detached_head",
                "HEAD is detached: check out a branch first",
            )
        })?;
    Ok(CurrentBranch {
        name,
        is_default: false,
    })
}

/// [`current_branch`], plus whether it is the default branch, for the
/// commands that refuse it (`delete`, `reset`). The lookup's warnings (GitHub
/// unavailable, stale `origin/HEAD`) go to stderr. A default branch that
/// cannot be read at all counts as none (`main` is still refused).
///
/// # Errors
///
/// As [`current_branch`]; `output` when stderr cannot be written.
pub fn current_branch_to_change(ctx: &mut Context<'_>) -> Result<CurrentBranch, Failure> {
    let mut current = current_branch(ctx)?;
    if current.name == "main" {
        return Ok(current);
    }
    let git = Git::new(ctx.runner, &ctx.cwd);
    let found = default_branch::lookup(ctx.runner, &ctx.cwd, &git).unwrap_or_default();
    write_warnings(ctx.err, &found.warnings).kind("output")?;
    current.is_default = found.name.as_deref() == Some(current.name.as_str());
    Ok(current)
}

/// The Neon project ID, as a [`Failure`].
///
/// # Errors
///
/// `config` when `NEON_PROJECT_ID` is missing.
pub fn require_project(ctx: &Context<'_>) -> Result<String, Failure> {
    ctx.config
        .require_neon_project()
        .map(str::to_owned)
        .kind("config")
}
