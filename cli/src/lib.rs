//! `progenes`: worktree and Neon database tooling for Progenes projects.

pub mod cmd;
pub mod config;
pub mod envfile;
pub mod execute;
pub mod model;
pub mod output;
pub mod plan;
pub mod sys;
pub mod tui;

pub use cmd::{Cli, Context, Status};

use anyhow::Context as _;

/// Dispatches a parsed command line to its handler with the real process
/// environment: [`sys::exec::RealRunner`], current directory, environment
/// variables, stdout and stderr.
///
/// # Errors
///
/// Returns the handler's error; the binary prints it and exits with code 1.
pub fn run(cli: &Cli) -> anyhow::Result<Status> {
    let cwd = std::env::current_dir().context("cannot read the current directory")?;
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let mut ctx = Context {
        runner: &sys::exec::RealRunner,
        cwd,
        config: config::Config::from_env(),
        out: &mut out,
        err: &mut err,
        ui: &mut cmd::interactive::RealUiProvider,
    };
    run_with(cli, &mut ctx)
}

/// Dispatches a parsed command line with an injected [`Context`] (tests).
///
/// # Errors
///
/// Returns the handler's error.
pub fn run_with(cli: &Cli, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    cmd::run(&cli.command, ctx)
}
