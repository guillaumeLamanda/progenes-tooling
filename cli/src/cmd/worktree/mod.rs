//! `progenes worktree …`

pub mod cleanup;
pub mod screen;
pub mod status;

use anyhow::bail;
use clap::{Args, Subcommand};

use super::{Context, ListOrDryRun, Status};
use crate::execute::DEFAULT_JOBS;

/// Options of `worktree cleanup`.
#[derive(Debug, Args)]
pub struct CleanupArgs {
    #[command(flatten)]
    pub output: ListOrDryRun,
    /// Worktree removals run in parallel (local branch and Neon deletions
    /// always run one at a time; 1 = one item after the other)
    #[arg(long, value_name = "N", default_value_t = DEFAULT_JOBS, value_parser = parse_jobs)]
    pub jobs: usize,
}

impl Default for CleanupArgs {
    fn default() -> Self {
        Self {
            output: ListOrDryRun::default(),
            jobs: DEFAULT_JOBS,
        }
    }
}

fn parse_jobs(text: &str) -> Result<usize, String> {
    match text.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => Err("expected a whole number, at least 1".to_owned()),
    }
}

#[derive(Debug, Subcommand)]
pub enum WorktreeCommand {
    /// Remove worktrees, with their local and Neon branches
    Cleanup(CleanupArgs),
    /// Stop worktrees under <main checkout>/.worktrees from loading the main checkout's mise config
    Ceiling,
}

/// Runs a `worktree` subcommand.
///
/// # Errors
///
/// Returns the handler's error; unimplemented subcommands fail.
pub fn run(command: &WorktreeCommand, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    match command {
        WorktreeCommand::Cleanup(opts) => cleanup::run(opts, ctx),
        WorktreeCommand::Ceiling => bail!("worktree ceiling: not implemented yet"),
    }
}
