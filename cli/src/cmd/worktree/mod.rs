//! `progenes worktree …`

pub mod cleanup;
pub mod screen;

use anyhow::bail;
use clap::Subcommand;

use super::{Context, ListOrDryRun, Status};

#[derive(Debug, Subcommand)]
pub enum WorktreeCommand {
    /// Remove worktrees, with their local and Neon branches
    Cleanup(ListOrDryRun),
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
