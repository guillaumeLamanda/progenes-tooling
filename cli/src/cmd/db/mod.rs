//! `progenes db …`

pub mod cleanup;
pub mod plan;
pub mod screen;

use anyhow::bail;
use clap::Subcommand;

use super::{Context, ListFormat, ListOrDryRun, Status};

#[derive(Debug, Subcommand)]
pub enum DbCommand {
    /// Create or reuse the Neon branch for the current git branch and write its URLs
    Sync,
    /// Show the Neon branch linked to the current git branch
    Status,
    /// List Neon branches
    List(ListFormat),
    /// Delete the Neon branch of the current git branch
    Delete,
    /// Delete then recreate the Neon branch of the current git branch
    Reset,
    /// Delete Neon branches, highlighting orphans
    Cleanup(ListOrDryRun),
}

/// Runs a `db` subcommand.
///
/// # Errors
///
/// Returns the handler's error; unimplemented subcommands fail.
pub fn run(command: &DbCommand, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    match command {
        DbCommand::Sync => bail!("db sync: not implemented yet"),
        DbCommand::Status => bail!("db status: not implemented yet"),
        DbCommand::List(_) => bail!("db list: not implemented yet"),
        DbCommand::Delete => bail!("db delete: not implemented yet"),
        DbCommand::Reset => bail!("db reset: not implemented yet"),
        DbCommand::Cleanup(opts) => cleanup::run(opts, ctx),
    }
}
