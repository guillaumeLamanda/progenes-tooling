//! `progenes worktree …`

pub mod agent;
pub mod ceiling;
pub mod cleanup;
pub mod screen;
pub mod status;

use clap::{ArgGroup, Args, Subcommand};

use super::{ConfirmArgs, Context, ListOrDryRun, Status};
use crate::execute::DEFAULT_JOBS;

/// Options of `worktree cleanup`.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("selection").multiple(true)))]
pub struct CleanupArgs {
    #[command(flatten)]
    pub output: ListOrDryRun,
    /// Worktrees to remove without the TUI: a path (absolute, or relative to
    /// the current directory) or an exact branch name
    #[arg(long, value_name = "WORKTREE", num_args = 1.., group = "selection")]
    pub select: Vec<String>,
    /// Keep the local branches of the selected worktrees (default: delete them)
    #[arg(long, requires = "selection")]
    pub keep_branch: bool,
    /// Keep the Neon branches of the selected worktrees (default: delete them)
    #[arg(long, requires = "selection")]
    pub keep_neon: bool,
    #[command(flatten)]
    pub confirmation: ConfirmArgs,
    /// Worktree removals run in parallel (local branch and Neon deletions
    /// always run one at a time; 1 = one item after the other)
    #[arg(long, value_name = "N", default_value_t = DEFAULT_JOBS, value_parser = parse_jobs)]
    pub jobs: usize,
}

impl Default for CleanupArgs {
    fn default() -> Self {
        Self {
            output: ListOrDryRun::default(),
            select: Vec::new(),
            keep_branch: false,
            keep_neon: false,
            confirmation: ConfirmArgs::default(),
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
    #[command(after_long_help = cleanup::HELP)]
    Cleanup(CleanupArgs),
    /// Stop worktrees under <main checkout>/.worktrees and .claude/worktrees from loading the main checkout's mise config
    Ceiling(ceiling::CeilingArgs),
}

impl WorktreeCommand {
    /// Whether `--json` was given.
    #[must_use]
    pub fn json(&self) -> bool {
        match self {
            Self::Cleanup(args) => args.output.json,
            Self::Ceiling(args) => args.json,
        }
    }
}

/// Runs a `worktree` subcommand.
///
/// # Errors
///
/// Returns the handler's error.
pub fn run(command: &WorktreeCommand, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    match command {
        WorktreeCommand::Cleanup(opts) => cleanup::run(opts, ctx),
        WorktreeCommand::Ceiling(opts) => ceiling::run(opts, ctx),
    }
}
