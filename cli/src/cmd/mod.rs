//! Command-line surface (clap derive) and command handlers.

pub mod agent;
pub mod completion;
pub mod db;
pub mod interactive;
pub mod outcome;
pub mod worktree;

use std::io::Write;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::config::Config;
use crate::sys::exec::Runner;
use interactive::UiProvider;

/// Long help of the root command: points agents to the non-interactive
/// contract.
pub const LONG_ABOUT: &str = "\
Worktree and Neon database tooling for Progenes projects.

On a terminal, `worktree cleanup` and `db cleanup` open a full-screen TUI. Everything the TUI does
also runs without a terminal (agents, scripts): choose with --select (and --orphans/--archived for
db cleanup), preview with --dry-run --json, then run with --yes or --confirm \"<phrase>\" as the
preview says. Safety checks are the same as in the TUI.

With --json, stdout holds exactly one JSON document, errors included:
{\"error\": {\"kind\": \"...\", \"message\": \"...\"}}. Progress and messages go to stderr.
Exit codes: 0 success, 1 error or at least one failed item, 2 invalid usage or missing
confirmation, 128+N on signal N (130 Ctrl-C, 143 SIGTERM).

Full contract: skills/progenes/references/cli-contract.md. Examples: progenes <command> <subcommand> --help.";

/// Worktree and Neon database tooling for Progenes projects.
#[derive(Debug, Parser)]
#[command(
    name = "progenes",
    version,
    about,
    long_about = LONG_ABOUT,
    propagate_version = true
)]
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
    /// Print the shell completion script
    #[command(after_long_help = completion::HELP)]
    Completion(completion::CompletionArgs),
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
/// `--list` prints the inventory table and excludes everything else.
/// `--json` alone prints the inventory as JSON; with a selection it prints
/// the plan (`--dry-run`), the report, or the error. `--dry-run` alone opens
/// the TUI without running anything. A command that flattens this struct
/// must define the argument group `selection`.
#[derive(Debug, Default, Args)]
pub struct ListOrDryRun {
    /// Print the inventory as a text table instead of opening the TUI
    #[arg(long, conflicts_with_all = ["json", "dry_run", "selection"])]
    pub list: bool,
    /// Print JSON on stdout: the inventory alone, else the plan (--dry-run),
    /// the report, or the error
    #[arg(long)]
    pub json: bool,
    /// Show the planned actions without running them
    #[arg(long)]
    pub dry_run: bool,
}

/// Confirmation of a selection run without the TUI (`selection` group
/// required, like [`ListOrDryRun`]).
#[derive(Debug, Default, Clone, Args)]
pub struct ConfirmArgs {
    /// Confirm a plan that only needs `y` (refused when the plan needs a phrase)
    #[arg(long, requires = "selection", conflicts_with_all = ["confirm", "dry_run"])]
    pub yes: bool,
    /// Confirm a risky plan with its exact phrase, e.g. "discard changes" or "delete in use"
    #[arg(
        long,
        value_name = "PHRASE",
        requires = "selection",
        conflicts_with = "dry_run"
    )]
    pub confirm: Option<String>,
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
    /// Invalid usage: bad arguments, missing or wrong confirmation,
    /// interactive mode without a terminal (the message is printed).
    Usage,
    /// Stopped by a signal, or Ctrl-C in the TUI (`SIGINT`).
    Interrupted(i32),
}

impl Status {
    /// Process exit code: 0, 1, 2 (usage, like clap), or 128 + the signal
    /// number (130 SIGINT, 143 SIGTERM, 129 SIGHUP).
    #[must_use]
    pub fn code(self) -> u8 {
        match self {
            Self::Success => 0,
            Self::Failed => 1,
            Self::Usage => 2,
            Self::Interrupted(signal) => {
                u8::try_from(128 + signal.clamp(0, 127)).unwrap_or(u8::MAX)
            }
        }
    }
}

impl Command {
    /// Whether `--json` was given: then stdout holds exactly one JSON
    /// document, an error included.
    #[must_use]
    pub fn json(&self) -> bool {
        match self {
            Self::Worktree(cmd) => cmd.json(),
            Self::Db(cmd) => cmd.json(),
            Self::Completion(_) => false,
        }
    }
}

/// Runs a top-level command. An error that escapes the handler goes through
/// [`outcome::fail_any`]: under `--json` it becomes the error document on
/// stdout; a usage error prints `error: …` and gives [`Status::Usage`].
///
/// # Errors
///
/// Any other error without `--json` (`main` prints it, exit code 1), or
/// writing the outcome failed.
pub fn run(command: &Command, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    let result = match command {
        Command::Worktree(cmd) => worktree::run(cmd, ctx),
        Command::Db(cmd) => db::run(cmd, ctx),
        Command::Completion(args) => completion::run(args, ctx),
    };
    match result {
        Ok(status) => Ok(status),
        Err(err) => outcome::fail_any(ctx, command.json(), err),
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
        use clap::error::ErrorKind::{ArgumentConflict, MissingRequiredArgument};
        for (argv, kind) in [
            (
                &["worktree", "cleanup", "--list", "--json"][..],
                ArgumentConflict,
            ),
            (
                &["worktree", "cleanup", "--list", "--select", "x"],
                ArgumentConflict,
            ),
            (&["db", "cleanup", "--list", "--dry-run"], ArgumentConflict),
            (&["db", "cleanup", "--list", "--orphans"], ArgumentConflict),
            (
                &[
                    "worktree",
                    "cleanup",
                    "--select",
                    "x",
                    "--yes",
                    "--confirm",
                    "p",
                ],
                ArgumentConflict,
            ),
            (
                &["worktree", "cleanup", "--select", "x", "--dry-run", "--yes"],
                ArgumentConflict,
            ),
            (
                &["db", "cleanup", "--orphans", "--dry-run", "--confirm", "p"],
                ArgumentConflict,
            ),
            (&["worktree", "cleanup", "--yes"], MissingRequiredArgument),
            (
                &["worktree", "cleanup", "--keep-branch"],
                MissingRequiredArgument,
            ),
            (
                &["db", "cleanup", "--confirm", "delete in use"],
                MissingRequiredArgument,
            ),
        ] {
            let argv = std::iter::once("progenes").chain(argv.iter().copied());
            let err = Cli::try_parse_from(argv).unwrap_err();
            assert_eq!(err.kind(), kind, "{err}");
            assert_eq!(err.exit_code(), 2);
        }
    }

    #[test]
    fn json_combines_with_dry_run_and_selection() {
        for (argv, json) in [
            (&["worktree", "cleanup", "--json"][..], true),
            (
                &[
                    "worktree",
                    "cleanup",
                    "--dry-run",
                    "--json",
                    "--select",
                    "a",
                    "b",
                ],
                true,
            ),
            (
                &[
                    "worktree",
                    "cleanup",
                    "--select",
                    "a",
                    "--keep-neon",
                    "--yes",
                    "--json",
                ],
                true,
            ),
            (&["worktree", "ceiling", "--json"], true),
            (&["db", "cleanup", "--json", "--dry-run"], true),
            (&["db", "sync", "--json"], true),
            (
                &[
                    "db",
                    "cleanup",
                    "--orphans",
                    "--archived",
                    "--select",
                    "br-1",
                    "--yes",
                ],
                false,
            ),
        ] {
            let argv = std::iter::once("progenes").chain(argv.iter().copied());
            let cli = Cli::try_parse_from(argv).unwrap();
            assert_eq!(cli.command.json(), json);
        }
        let cli = Cli::try_parse_from([
            "progenes", "worktree", "cleanup", "--select", "a", "--select", "b",
        ])
        .unwrap();
        let Command::Worktree(worktree::WorktreeCommand::Cleanup(args)) = cli.command else {
            panic!()
        };
        assert_eq!(args.select, ["a", "b"]);
        assert!(!args.output.json);
    }

    #[test]
    fn status_codes() {
        assert_eq!(Status::Success.code(), 0);
        assert_eq!(Status::Failed.code(), 1);
        assert_eq!(Status::Usage.code(), 2);
        assert_eq!(Status::Interrupted(2).code(), 130);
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
