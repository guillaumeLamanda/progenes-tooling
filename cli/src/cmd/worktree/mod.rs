//! `progenes worktree …`

use anyhow::bail;
use clap::Subcommand;

use super::ListOrDryRun;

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
/// Every subcommand fails until it is implemented.
pub fn run(command: &WorktreeCommand) -> anyhow::Result<()> {
    match command {
        WorktreeCommand::Cleanup(_) => bail!("worktree cleanup: not implemented yet"),
        WorktreeCommand::Ceiling => bail!("worktree ceiling: not implemented yet"),
    }
}
