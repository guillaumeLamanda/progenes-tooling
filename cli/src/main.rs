use std::process::ExitCode;

use clap::Parser;
use clap::error::ErrorKind;
use progenes_cli::Cli;
use progenes_cli::cmd::completion;
use progenes_cli::cmd::outcome::{Failure, write_error};

/// Exit codes: 0 success or cancelled, 1 error or a failed deletion, 2
/// invalid usage or missing confirmation, 128 + signal when interrupted
/// (130 SIGINT/Ctrl-C, 143 SIGTERM, 129 SIGHUP).
fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(path) = completion::usage_spec_request(&args) {
        return match completion::write_usage_spec(&path, &mut std::io::stdout()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err:#}");
                ExitCode::from(2)
            }
        };
    }
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => return usage_error(&err),
    };
    match progenes_cli::run(&cli) {
        Ok(status) => ExitCode::from(status.code()),
        Err(err) => {
            if cli.command.json() {
                // An error before any handler ran (current directory unreadable).
                let failure = Failure::from_error("error", err);
                let _ = write_error(&mut std::io::stdout(), &mut std::io::stderr(), &failure);
            } else {
                eprintln!("error: {err:#}");
            }
            ExitCode::FAILURE
        }
    }
}

/// A command line clap refused. With `--json` among the arguments, stdout
/// still gets one error document (`kind: "usage"`); clap's message goes to
/// stderr either way. `--help` and `--version` print normally.
fn usage_error(err: &clap::Error) -> ExitCode {
    let json = std::env::args_os().any(|arg| arg == "--json");
    if json
        && !matches!(
            err.kind(),
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
        )
    {
        let message = err.render().to_string();
        let message = message
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("invalid usage")
            .trim_start_matches("error: ")
            .to_owned();
        let _ = err.print();
        let _ = progenes_cli::cmd::outcome::write_json(
            &mut std::io::stdout(),
            &serde_json::json!({"error": {"kind": "usage", "message": message}}),
        );
        return ExitCode::from(2);
    }
    err.exit()
}
