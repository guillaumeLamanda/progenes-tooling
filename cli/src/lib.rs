//! `progenes`: worktree and Neon database tooling for Progenes projects.

pub mod cmd;
pub mod sys;

pub use cmd::Cli;

/// Dispatches a parsed command line to its handler.
///
/// # Errors
///
/// Returns the handler's error; the binary prints it and exits with code 1.
pub fn run(cli: &Cli) -> anyhow::Result<()> {
    cmd::run(&cli.command)
}
