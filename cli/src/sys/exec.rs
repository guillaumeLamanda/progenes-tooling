//! Subprocess abstraction: a [`Cmd`] description, its captured [`Output`], and
//! the [`Runner`] trait with a real ([`RealRunner`]) and a scripted
//! ([`FakeRunner`]) implementation.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, anyhow};

/// A command to run: program, arguments, working directory, environment and
/// optional stdin. Arguments stay [`OsString`] so paths are never converted
/// lossily.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cmd {
    program: OsString,
    args: Vec<OsString>,
    cwd: Option<PathBuf>,
    env: Vec<(OsString, OsString)>,
    env_remove: Vec<OsString>,
    stdin: Option<Vec<u8>>,
}

impl Cmd {
    /// Starts a command for `program` (looked up in `PATH`).
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Self {
            program: program.as_ref().to_owned(),
            ..Self::default()
        }
    }

    /// Appends one argument.
    #[must_use]
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    /// Appends several arguments.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|a| a.as_ref().to_owned()));
        self
    }

    /// Sets the working directory of the child process.
    #[must_use]
    pub fn current_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.cwd = Some(dir.as_ref().to_owned());
        self
    }

    /// Sets an environment variable for the child process.
    #[must_use]
    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.env
            .push((key.as_ref().to_owned(), value.as_ref().to_owned()));
        self
    }

    /// Removes an inherited environment variable from the child process.
    #[must_use]
    pub fn env_remove(mut self, key: impl AsRef<OsStr>) -> Self {
        self.env_remove.push(key.as_ref().to_owned());
        self
    }

    /// Feeds `input` to the child's stdin. Without it, stdin is `/dev/null`.
    #[must_use]
    pub fn stdin(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(input.into());
        self
    }

    /// The program name.
    #[must_use]
    pub fn program(&self) -> &OsStr {
        &self.program
    }

    /// The arguments, without the program.
    #[must_use]
    pub fn get_args(&self) -> &[OsString] {
        &self.args
    }

    /// The working directory, if set.
    #[must_use]
    pub fn get_current_dir(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }

    /// The variables set on top of the inherited environment.
    #[must_use]
    pub fn get_envs(&self) -> &[(OsString, OsString)] {
        &self.env
    }

    /// The variables removed from the inherited environment.
    #[must_use]
    pub fn get_env_removes(&self) -> &[OsString] {
        &self.env_remove
    }

    /// The stdin payload, if any.
    #[must_use]
    pub fn get_stdin(&self) -> Option<&[u8]> {
        self.stdin.as_deref()
    }

    /// Program followed by its arguments.
    pub fn argv(&self) -> impl Iterator<Item = &OsStr> {
        std::iter::once(self.program.as_os_str()).chain(self.args.iter().map(OsString::as_os_str))
    }
}

/// Lossy, space-separated `program args…` for messages. Not shell-quoted.
impl fmt::Display for Cmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, part) in self.argv().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{}", part.display())?;
        }
        Ok(())
    }
}

/// Captured result of a finished process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// Exit code; `None` when the process was killed by a signal.
    pub status: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    /// Builds an output from its parts.
    pub fn new(
        status: Option<i32>,
        stdout: impl Into<Vec<u8>>,
        stderr: impl Into<Vec<u8>>,
    ) -> Self {
        Self {
            status,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    /// Exit code 0 with the given stdout.
    pub fn ok(stdout: impl Into<Vec<u8>>) -> Self {
        Self::new(Some(0), stdout, Vec::new())
    }

    /// Non-zero exit `code` with the given stderr.
    pub fn failure(code: i32, stderr: impl Into<Vec<u8>>) -> Self {
        Self::new(Some(code), Vec::new(), stderr)
    }

    /// Whether the process exited with code 0.
    #[must_use]
    pub fn success(&self) -> bool {
        self.status == Some(0)
    }

    /// Stdout as text, invalid UTF-8 replaced. For display, not for paths.
    #[must_use]
    pub fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Stderr as trimmed text, invalid UTF-8 replaced.
    #[must_use]
    pub fn stderr_str(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim().to_owned()
    }

    /// Returns `self` on success, otherwise a [`CommandError`] naming `cmd`.
    ///
    /// # Errors
    ///
    /// A [`CommandError`] (wrapped in [`anyhow::Error`]) on a non-zero exit or a signal.
    pub fn check(self, cmd: &Cmd) -> anyhow::Result<Self> {
        if self.success() {
            Ok(self)
        } else {
            Err(CommandError {
                command: cmd.to_string(),
                status: self.status,
                stderr: self.stderr_str(),
            }
            .into())
        }
    }
}

/// A command that ran but failed. Reachable with `anyhow::Error::downcast_ref`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandError {
    /// Lossy `program args…`.
    pub command: String,
    /// Exit code, `None` for a signal.
    pub status: Option<i32>,
    /// Trimmed stderr.
    pub stderr: String,
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(code) => write!(f, "`{}` failed with exit code {code}", self.command)?,
            None => write!(f, "`{}` was killed by a signal", self.command)?,
        }
        if !self.stderr.is_empty() {
            write!(f, ": {}", self.stderr)?;
        }
        Ok(())
    }
}

impl std::error::Error for CommandError {}

/// Runs commands and captures their output.
///
/// `Send + Sync` so a runner can be shared with a worker thread (TUI phases).
pub trait Runner: Send + Sync {
    /// Runs `cmd` to completion, capturing stdout and stderr.
    ///
    /// # Errors
    ///
    /// Only when the process cannot be started or waited for. A non-zero exit
    /// is an [`Output`]; use [`Output::check`] to turn it into an error.
    fn run(&self, cmd: &Cmd) -> anyhow::Result<Output>;
}

/// Runs real processes with [`std::process::Command`]. stdout and stderr are
/// always captured; stdin is `/dev/null` unless [`Cmd::stdin`] was set.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealRunner;

impl Runner for RealRunner {
    fn run(&self, cmd: &Cmd) -> anyhow::Result<Output> {
        let mut command = Command::new(&cmd.program);
        command
            .args(&cmd.args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if cmd.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        if let Some(dir) = &cmd.cwd {
            command.current_dir(dir);
        }
        for key in &cmd.env_remove {
            command.env_remove(key);
        }
        for (key, value) in &cmd.env {
            command.env(key, value);
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("cannot run `{cmd}`"))?;
        let child_stdin = child.stdin.take();
        // Feed stdin from a scoped thread while wait_with_output drains the
        // pipes, so a large payload cannot deadlock against a full stdout.
        let output = std::thread::scope(|scope| {
            if let (Some(mut pipe), Some(input)) = (child_stdin, cmd.stdin.as_deref()) {
                scope.spawn(move || {
                    // A child that exits without reading stdin closes the
                    // pipe; that is its business, its exit status tells.
                    let _ = pipe.write_all(input);
                });
            }
            child.wait_with_output()
        })
        .with_context(|| format!("cannot wait for `{cmd}`"))?;
        Ok(Output {
            status: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

type Predicate = Box<dyn Fn(&Cmd) -> bool + Send + Sync>;

enum Matcher {
    /// Program + args equal.
    Exact(Vec<OsString>),
    /// Program + args start with these.
    Prefix(Vec<OsString>),
    Predicate(Predicate),
}

impl Matcher {
    fn matches(&self, cmd: &Cmd) -> bool {
        match self {
            Self::Exact(argv) => cmd.argv().eq(argv.iter().map(OsString::as_os_str)),
            Self::Prefix(prefix) => {
                let argv: Vec<&OsStr> = cmd.argv().collect();
                argv.len() >= prefix.len()
                    && argv.iter().zip(prefix).all(|(a, p)| *a == p.as_os_str())
            }
            Self::Predicate(pred) => pred(cmd),
        }
    }
}

struct Rule {
    matcher: Matcher,
    response: Result<Output, String>,
    once: bool,
}

#[derive(Default)]
struct FakeState {
    rules: Vec<Rule>,
    calls: Vec<Cmd>,
    unexpected: Vec<Cmd>,
}

/// Scripted [`Runner`] for tests.
///
/// Rules are tried in insertion order; the first match answers. `*_once`
/// rules are consumed by their first match, so a once-rule placed before a
/// permanent one scripts a sequence (first answer, then the steady answer).
/// Every call is recorded. A call no rule matches returns an error and is
/// recorded in [`FakeRunner::unexpected`].
#[derive(Default)]
pub struct FakeRunner {
    state: Mutex<FakeState>,
}

impl fmt::Debug for FakeRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.lock();
        f.debug_struct("FakeRunner")
            .field("rules", &state.rules.len())
            .field("calls", &state.calls)
            .field("unexpected", &state.unexpected)
            .finish()
    }
}

fn to_argv<I, S>(argv: I) -> Vec<OsString>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    argv.into_iter().map(|a| a.as_ref().to_owned()).collect()
}

impl FakeRunner {
    /// An empty fake: every call is unexpected until rules are added.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        // A panic while holding the lock only happens in a failing test; the
        // recorded state is still the most useful thing to show.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, matcher: Matcher, response: Result<Output, String>, once: bool) -> &Self {
        self.lock().rules.push(Rule {
            matcher,
            response,
            once,
        });
        self
    }

    /// Answers `output` whenever program + args equal `argv` (`argv[0]` is the program).
    pub fn on<I, S>(&self, argv: I, output: Output) -> &Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.push(Matcher::Exact(to_argv(argv)), Ok(output), false)
    }

    /// Like [`FakeRunner::on`], but answers only the first matching call.
    pub fn on_once<I, S>(&self, argv: I, output: Output) -> &Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.push(Matcher::Exact(to_argv(argv)), Ok(output), true)
    }

    /// Answers `output` whenever program + args start with `prefix`.
    pub fn on_prefix<I, S>(&self, prefix: I, output: Output) -> &Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.push(Matcher::Prefix(to_argv(prefix)), Ok(output), false)
    }

    /// Answers `output` whenever `predicate` accepts the command.
    pub fn on_match(
        &self,
        predicate: impl Fn(&Cmd) -> bool + Send + Sync + 'static,
        output: Output,
    ) -> &Self {
        self.push(Matcher::Predicate(Box::new(predicate)), Ok(output), false)
    }

    /// Simulates a spawn failure (e.g. program not installed) for exact `argv`.
    pub fn on_spawn_error<I, S>(&self, argv: I, message: impl Into<String>) -> &Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.push(Matcher::Exact(to_argv(argv)), Err(message.into()), false)
    }

    /// Every command run so far, in order, unexpected ones included.
    pub fn calls(&self) -> Vec<Cmd> {
        self.lock().calls.clone()
    }

    /// Every call as lossy `program args…` strings, for terse assertions.
    pub fn call_lines(&self) -> Vec<String> {
        self.lock().calls.iter().map(ToString::to_string).collect()
    }

    /// Calls that matched no rule.
    pub fn unexpected(&self) -> Vec<Cmd> {
        self.lock().unexpected.clone()
    }

    /// Asserts that no call went unmatched.
    ///
    /// # Panics
    ///
    /// When at least one call matched no rule; the message lists them.
    pub fn assert_no_unexpected(&self) {
        let unexpected = self.unexpected();
        assert!(
            unexpected.is_empty(),
            "FakeRunner got unexpected calls:\n{}",
            unexpected
                .iter()
                .map(|c| format!("  {c}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}

impl Runner for FakeRunner {
    fn run(&self, cmd: &Cmd) -> anyhow::Result<Output> {
        let mut state = self.lock();
        state.calls.push(cmd.clone());
        let Some(index) = state.rules.iter().position(|r| r.matcher.matches(cmd)) else {
            state.unexpected.push(cmd.clone());
            return Err(anyhow!("FakeRunner: unexpected command `{cmd}`"));
        };
        let response = if state.rules[index].once {
            state.rules.remove(index).response
        } else {
            state.rules[index].response.clone()
        };
        response.map_err(|message| anyhow!("cannot run `{cmd}`: {message}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmd_builder_keeps_os_strings() {
        let cmd = Cmd::new("git")
            .arg("-C")
            .arg(Path::new("/tmp/a b"))
            .args(["status", "-z"])
            .current_dir("/tmp")
            .env("A", "1")
            .env_remove("GIT_DIR")
            .stdin("in");
        assert_eq!(cmd.program(), "git");
        assert_eq!(cmd.get_args(), ["-C", "/tmp/a b", "status", "-z"]);
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/tmp")));
        assert_eq!(cmd.get_envs(), [("A".into(), "1".into())]);
        assert_eq!(cmd.get_env_removes(), ["GIT_DIR"]);
        assert_eq!(cmd.get_stdin(), Some(&b"in"[..]));
        assert_eq!(cmd.to_string(), "git -C /tmp/a b status -z");
    }

    #[test]
    fn check_reports_command_and_stderr() {
        let cmd = Cmd::new("git").args(["branch", "-d", "x"]);
        let err = Output::failure(1, "error: not merged\n")
            .check(&cmd)
            .unwrap_err();
        let typed = err.downcast_ref::<CommandError>().unwrap();
        assert_eq!(typed.status, Some(1));
        assert_eq!(
            err.to_string(),
            "`git branch -d x` failed with exit code 1: error: not merged"
        );
        assert!(Output::ok("x").check(&cmd).is_ok());
        let signal = Output::new(None, "", "").check(&cmd).unwrap_err();
        assert_eq!(
            signal.to_string(),
            "`git branch -d x` was killed by a signal"
        );
    }

    #[test]
    fn real_runner_captures_output_status_and_stdin() {
        let out = RealRunner
            .run(
                &Cmd::new("sh")
                    .args(["-c", "cat; echo err >&2; exit 3"])
                    .stdin("hello"),
            )
            .unwrap();
        assert_eq!(out.status, Some(3));
        assert_eq!(out.stdout, b"hello");
        assert_eq!(out.stderr_str(), "err");
        assert!(!out.success());
    }

    #[test]
    fn real_runner_applies_cwd_and_env() {
        let out = RealRunner
            .run(
                &Cmd::new("sh")
                    .args(["-c", "pwd; echo \"$A-${HOME:-unset}\""])
                    .current_dir("/")
                    .env("A", "x")
                    .env_remove("HOME"),
            )
            .unwrap();
        assert_eq!(out.stdout_str(), "/\nx-unset\n");
    }

    #[test]
    fn real_runner_errors_when_program_is_missing() {
        let err = RealRunner
            .run(&Cmd::new("progenes-definitely-missing-program"))
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("cannot run `progenes-definitely-missing-program`")
        );
    }

    #[test]
    fn fake_runner_matches_exact_prefix_and_predicate() {
        let fake = FakeRunner::new();
        fake.on(["git", "status"], Output::ok("exact"))
            .on_prefix(["gh", "api"], Output::ok("prefix"))
            .on_match(|c| c.program() == "neonctl", Output::failure(2, "nope"));

        let run = |cmd: Cmd| fake.run(&cmd).unwrap();
        assert_eq!(run(Cmd::new("git").arg("status")).stdout, b"exact");
        assert_eq!(
            run(Cmd::new("gh").args(["api", "graphql"])).stdout,
            b"prefix"
        );
        assert_eq!(run(Cmd::new("neonctl").arg("branches")).status, Some(2));
        // Exact rules do not match longer argv.
        assert!(fake.run(&Cmd::new("git").args(["status", "-z"])).is_err());

        assert_eq!(
            fake.call_lines(),
            [
                "git status",
                "gh api graphql",
                "neonctl branches",
                "git status -z"
            ]
        );
        assert_eq!(fake.unexpected().len(), 1);
    }

    #[test]
    fn fake_runner_once_rules_script_a_sequence() {
        let fake = FakeRunner::new();
        fake.on_once(["git", "rev-parse"], Output::ok("first"))
            .on(["git", "rev-parse"], Output::ok("steady"));
        let cmd = Cmd::new("git").arg("rev-parse");
        assert_eq!(fake.run(&cmd).unwrap().stdout, b"first");
        assert_eq!(fake.run(&cmd).unwrap().stdout, b"steady");
        assert_eq!(fake.run(&cmd).unwrap().stdout, b"steady");
        fake.assert_no_unexpected();
    }

    #[test]
    fn fake_runner_reports_unexpected_and_spawn_errors() {
        let fake = FakeRunner::new();
        fake.on_spawn_error(["vc"], "not installed");
        let err = fake.run(&Cmd::new("vc")).unwrap_err();
        assert_eq!(err.to_string(), "cannot run `vc`: not installed");
        let err = fake.run(&Cmd::new("git").arg("push")).unwrap_err();
        assert_eq!(err.to_string(), "FakeRunner: unexpected command `git push`");
        let panic = std::panic::catch_unwind(|| fake.assert_no_unexpected()).unwrap_err();
        let message = panic.downcast_ref::<String>().unwrap();
        assert!(message.contains("git push"), "{message}");
    }
}
