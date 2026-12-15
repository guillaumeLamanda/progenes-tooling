//! `progenes db …`
//!
//! `sync`, `status`, `list`, `delete` and `reset` work on the Neon branch of
//! the current git branch and never prompt. With `--json` they print exactly
//! one JSON object on stdout, an error included (`{"error": {"kind",
//! "message"}}`, exit code 1); progress and human messages go to stderr.

pub mod cleanup;
pub mod delete;
pub mod list;
pub mod plan;
pub mod reset;
pub mod screen;
pub mod status;
pub mod sync;

use std::fmt;

use anyhow::{Context as _, anyhow};
use clap::{Args, Subcommand};
use serde::Serialize;

use super::{Context, ListFormat, ListOrDryRun, Status};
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
    Cleanup(ListOrDryRun),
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
        DbCommand::Cleanup(opts) => cleanup::run(opts, ctx),
    }
}

/// An error with a stable `snake_case` kind for the JSON error document.
#[derive(Debug)]
pub struct Failure {
    /// `config`, `git`, `detached_head`, `refused`, `not_found`, `neon`,
    /// `vercel`, `connection_string`, `env_file`, `output`.
    pub kind: &'static str,
    pub error: anyhow::Error,
}

impl Failure {
    pub fn new(kind: &'static str, message: impl fmt::Display) -> Self {
        Self {
            kind,
            error: anyhow!("{message}"),
        }
    }
}

/// Tags an error with its [`Failure::kind`].
pub trait KindExt<T> {
    /// # Errors
    ///
    /// The original error, tagged.
    fn kind(self, kind: &'static str) -> Result<T, Failure>;
}

impl<T, E: Into<anyhow::Error>> KindExt<T> for Result<T, E> {
    fn kind(self, kind: &'static str) -> Result<T, Failure> {
        self.map_err(|e| Failure {
            kind,
            error: e.into(),
        })
    }
}

#[derive(Serialize)]
struct ErrorDoc<'a> {
    error: ErrorBody<'a>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    kind: &'a str,
    message: String,
}

/// Prints the outcome of a command: the report as JSON on stdout (`json`),
/// or through `human`. A failure under `--json` becomes the error document
/// on stdout (and `error: …` on stderr) with [`Status::Failed`]; without
/// `--json` it is returned so `main` prints it.
///
/// # Errors
///
/// When writing fails, or the failure without `--json`.
pub fn finish<R: Serialize>(
    ctx: &mut Context<'_>,
    json: bool,
    result: Result<R, Failure>,
    human: impl FnOnce(&R, &mut Context<'_>) -> anyhow::Result<()>,
    status: impl FnOnce(&R) -> Status,
) -> anyhow::Result<Status> {
    match (result, json) {
        (Ok(report), true) => {
            write_json(ctx, &report)?;
            Ok(status(&report))
        }
        (Ok(report), false) => {
            human(&report, ctx)?;
            Ok(status(&report))
        }
        (Err(failure), true) => {
            let message = format!("{:#}", failure.error);
            writeln!(ctx.err, "error: {message}")?;
            write_json(
                ctx,
                &ErrorDoc {
                    error: ErrorBody {
                        kind: failure.kind,
                        message,
                    },
                },
            )?;
            Ok(Status::Failed)
        }
        (Err(failure), false) => Err(failure.error),
    }
}

fn write_json<T: Serialize>(ctx: &mut Context<'_>, value: &T) -> anyhow::Result<()> {
    serde_json::to_writer_pretty(&mut *ctx.out, value).context("cannot write JSON")?;
    writeln!(ctx.out)?;
    Ok(())
}

/// The checked-out git branch and whether it is a production branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentBranch {
    pub name: String,
    /// `main`, or the repository's default branch (`origin/HEAD`): its
    /// database is Vercel's, never a Neon preview branch.
    pub production: bool,
}

/// Reads the current branch of the repository at `ctx.cwd`.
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
    // An unreadable origin/HEAD only leaves `main` as production.
    let production =
        name == "main" || git.default_branch().ok().flatten().as_deref() == Some(name.as_str());
    Ok(CurrentBranch { name, production })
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
