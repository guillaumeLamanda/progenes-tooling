//! Shell completion: `progenes completion <shell>` prints a completion script,
//! and the hidden `--usage-spec` flag prints the usage spec (<https://usage.jdx.dev>)
//! of a command, which the mise relays mount (`#USAGE mount`) so that
//! `mise run <task> <TAB>` completes the command's flags.

use std::ffi::OsString;
use std::io::Write;

use anyhow::{Context as _, bail};
use clap::{Args, CommandFactory as _};
use clap_complete::Shell;

use super::{Cli, Context, Status};

pub const USAGE_SPEC_FLAG: &str = "--usage-spec";

pub const HELP: &str = "\
Examples:
  progenes completion zsh > \"${fpath[1]}/_progenes\"
  progenes completion bash > ~/.local/share/bash-completion/completions/progenes
  progenes completion fish > ~/.config/fish/completions/progenes.fish

Completes the binary called directly. `mise run db:<TAB>` / `worktree:<TAB>` complete through
mise's own completion (`mise completion`).";

#[derive(Debug, Args)]
pub struct CompletionArgs {
    /// Shell to print the completion script for
    pub shell: Shell,
}

/// Prints the completion script of `progenes` for `args.shell`.
///
/// # Errors
///
/// Writing to stdout failed.
pub fn run(args: &CompletionArgs, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    let mut cmd = Cli::command();
    clap_complete::generate(args.shell, &mut cmd, "progenes", ctx.out);
    ctx.out
        .flush()
        .context("cannot write the completion script")?;
    Ok(Status::Success)
}

/// The command path before `--usage-spec` (`["db", "list"]` for
/// `progenes db list --usage-spec`), or `None` without the flag.
#[must_use]
pub fn usage_spec_request(args: &[OsString]) -> Option<Vec<String>> {
    let position = args.iter().position(|arg| arg == USAGE_SPEC_FLAG)?;
    Some(
        args[..position]
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect(),
    )
}

/// Writes the usage spec of the command at `path` (empty: the root), named
/// after its full path so the spec reads as `progenes db list`.
///
/// # Errors
///
/// `path` names no command, or writing failed.
pub fn write_usage_spec(path: &[String], out: &mut dyn Write) -> anyhow::Result<()> {
    let mut cmd = Cli::command();
    cmd.build();
    let mut current = &mut cmd;
    for name in path {
        current = match current.find_subcommand_mut(name) {
            Some(sub) => sub,
            None => bail!("unknown command for {USAGE_SPEC_FLAG}: {}", path.join(" ")),
        };
    }
    let name = std::iter::once("progenes")
        .chain(path.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    let mut buf = Vec::new();
    clap_usage::generate(current, name, &mut buf);
    out.write_all(&buf)?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn usage_spec_request_takes_the_command_path() {
        assert_eq!(usage_spec_request(&os(&["db", "list"])), None);
        assert_eq!(
            usage_spec_request(&os(&["db", "list", "--usage-spec"])),
            Some(vec!["db".into(), "list".into()])
        );
        assert_eq!(usage_spec_request(&os(&["--usage-spec"])), Some(vec![]));
    }

    fn spec(path: &[&str]) -> String {
        let path: Vec<String> = path.iter().map(|s| (*s).to_owned()).collect();
        let mut out = Vec::new();
        write_usage_spec(&path, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn usage_spec_of_a_subcommand_has_its_flags() {
        let spec = spec(&["worktree", "cleanup"]);
        for flag in [
            "--select",
            "--dry-run",
            "--json",
            "--keep-neon",
            "--confirm",
        ] {
            assert!(spec.contains(flag), "{flag} missing from:\n{spec}");
        }
        assert!(!spec.contains("--orphans"), "{spec}");
    }

    #[test]
    fn usage_spec_rejects_an_unknown_command() {
        let mut out = Vec::new();
        assert!(write_usage_spec(&["nope".into()], &mut out).is_err());
    }

    #[test]
    fn completion_script_names_the_commands() {
        let mut out = Vec::new();
        clap_complete::generate(Shell::Zsh, &mut Cli::command(), "progenes", &mut out);
        let script = String::from_utf8(out).unwrap();
        assert!(script.contains("cleanup") && script.contains("sync"));
    }
}
