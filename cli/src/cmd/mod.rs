//! Command-line surface (clap derive) and command handlers.

pub mod db;
pub mod interactive;
pub mod worktree;

use std::io::Write;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::config::Config;
use crate::sys::exec::Runner;
use interactive::UiProvider;

/// Worktree and Neon database tooling for Progenes projects.
#[derive(Debug, Parser)]
#[command(name = "progenes", version, about, propagate_version = true)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Inspect and remove git worktrees
    #[command(subcommand)]
    Worktree(worktree::WorktreeCommand),
    /// Manage Neon database branches for git branches
    #[command(subcommand)]
    Db(db::DbCommand),
}

/// Output options for read-only listing commands.
#[derive(Debug, Default, Args)]
pub struct ListFormat {
    /// Print as JSON
    #[arg(long)]
    pub json: bool,
}

/// Output options for interactive destructive commands.
///
/// `--list` and `--json` print the inventory without the TUI; `--dry-run`
/// shows the planned actions without running them. They exclude each other.
#[derive(Debug, Default, Args)]
#[group(multiple = false)]
pub struct ListOrDryRun {
    /// Print the inventory as a text table instead of opening the TUI
    #[arg(long)]
    pub list: bool,
    /// Print the inventory as JSON instead of opening the TUI
    #[arg(long)]
    pub json: bool,
    /// Show the planned actions without running them
    #[arg(long)]
    pub dry_run: bool,
}

/// Everything a handler reads from the outside world, injectable in tests.
pub struct Context<'a> {
    /// Runs `git`, `gh`, `neon`, `vc`.
    pub runner: &'a dyn Runner,
    /// Working directory (the repository is found from it).
    pub cwd: PathBuf,
    pub config: Config,
    /// Standard output (tables, JSON).
    pub out: &'a mut dyn Write,
    /// Standard error (warnings).
    pub err: &'a mut dyn Write,
    /// Opens the full-screen UI of interactive commands
    /// ([`interactive::RealUiProvider`], [`interactive::NoUi`] or
    /// [`interactive::ScriptedUi`] in tests).
    pub ui: &'a mut dyn UiProvider,
}

/// How a command ended, when it did not fail outright.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Done, or cancelled by the user (`q`, `Esc`, answer "no").
    Success,
    /// At least one item failed (the summary is already printed).
    Failed,
    /// Stopped by a signal, or Ctrl-C in the TUI (`SIGINT`).
    Interrupted(i32),
}

impl Status {
    /// Process exit code: 0, 1, or 128 + the signal number
    /// (130 SIGINT, 143 SIGTERM, 129 SIGHUP).
    #[must_use]
    pub fn code(self) -> u8 {
        match self {
            Self::Success => 0,
            Self::Failed => 1,
            Self::Interrupted(signal) => {
                u8::try_from(128 + signal.clamp(0, 127)).unwrap_or(u8::MAX)
            }
        }
    }
}

/// Runs a top-level command.
///
/// # Errors
///
/// Returns the handler's error.
pub fn run(command: &Command, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    match command {
        Command::Worktree(cmd) => worktree::run(cmd, ctx),
        Command::Db(cmd) => db::run(cmd, ctx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn command_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn list_flags_conflict() {
        for argv in [
            ["progenes", "worktree", "cleanup", "--list", "--json"],
            ["progenes", "db", "cleanup", "--json", "--dry-run"],
        ] {
            let err = Cli::try_parse_from(argv).unwrap_err();
            assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn worktree_cleanup_jobs_defaults_to_4_and_must_be_positive() {
        let jobs = |argv: &[&str]| match Cli::try_parse_from(argv).map(|c| c.command) {
            Ok(Command::Worktree(worktree::WorktreeCommand::Cleanup(args))) => Ok(args.jobs),
            Ok(other) => panic!("{other:?}"),
            Err(e) => Err(e.kind()),
        };
        assert_eq!(jobs(&["progenes", "worktree", "cleanup"]), Ok(4));
        assert_eq!(
            jobs(&[
                "progenes",
                "worktree",
                "cleanup",
                "--dry-run",
                "--jobs",
                "1"
            ]),
            Ok(1)
        );
        assert_eq!(
            jobs(&["progenes", "worktree", "cleanup", "--jobs", "0"]),
            Err(clap::error::ErrorKind::ValueValidation)
        );
    }

    #[test]
    fn parses_db_list_json() {
        let cli = Cli::try_parse_from(["progenes", "db", "list", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Db(db::DbCommand::List(ListFormat { json: true }))
        ));
    }
}
