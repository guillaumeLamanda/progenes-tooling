use std::process::ExitCode;

use clap::Parser;
use progenes_cli::Cli;

/// Exit codes: 0 success or cancelled, 1 error or a failed deletion,
/// 128 + signal when interrupted (130 SIGINT/Ctrl-C, 143 SIGTERM, 129 SIGHUP).
fn main() -> ExitCode {
    let cli = Cli::parse();
    match progenes_cli::run(&cli) {
        Ok(status) => ExitCode::from(status.code()),
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}
