//! Shared fixtures: isolated git runner and temporary repositories.

#![allow(dead_code)] // Each integration test crate uses a subset.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use progenes_cli::sys::exec::{Cmd, Output, RealRunner, Runner};
use tempfile::TempDir;

/// [`RealRunner`] that isolates git from the user's config and from any
/// `GIT_*` variables inherited from a hook, like `tests/worktree-cleanup.sh`.
#[derive(Debug, Default)]
pub struct IsolatedRunner;

impl Runner for IsolatedRunner {
    fn run(&self, cmd: &Cmd) -> anyhow::Result<Output> {
        let cmd = [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
        ]
        .into_iter()
        .fold(cmd.clone(), Cmd::env_remove)
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com");
        RealRunner.run(&cmd)
    }
}

/// A temporary directory holding a repository at `<tmp>/repo` (branch `main`,
/// one commit of `tracked`). Linked worktrees go in `<tmp>/<name>`, outside
/// the main tree so they never make it dirty.
pub struct TestRepo {
    _tmp: TempDir,
    pub root: PathBuf,
    pub repo: PathBuf,
    pub runner: IsolatedRunner,
}

impl TestRepo {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        // Canonical so paths match what git reports (macOS /var -> /private/var).
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        let this = Self {
            _tmp: tmp,
            root,
            repo,
            runner: IsolatedRunner,
        };
        this.git_in(
            &this.root,
            ["init", "--quiet", "--initial-branch=main", "repo"],
        );
        this.write("tracked", "initial\n");
        this.git(["add", "tracked"]);
        this.git(["commit", "--quiet", "-m", "initial"]);
        this
    }

    /// Runs git in `dir`, panicking with stderr on failure.
    pub fn git_in<I, S>(&self, dir: &Path, args: I) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let cmd = Cmd::new("git").arg("-C").arg(dir).args(args);
        let out = self.runner.run(&cmd).unwrap();
        out.check(&cmd).unwrap()
    }

    /// Runs git in the main checkout.
    pub fn git<I, S>(&self, args: I) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.git_in(&self.repo, args)
    }

    /// Writes a file relative to the main checkout.
    pub fn write(&self, rel: &str, content: &str) {
        std::fs::write(self.repo.join(rel), content).unwrap();
    }

    /// Adds a linked worktree on a new branch `branch` at `<tmp>/<dir_name>`.
    pub fn add_worktree(&self, branch: &str, dir_name: &str) -> PathBuf {
        let path = self.root.join(dir_name);
        self.git([
            OsStr::new("worktree"),
            OsStr::new("add"),
            OsStr::new("--quiet"),
            OsStr::new("-b"),
            OsStr::new(branch),
            path.as_os_str(),
        ]);
        path
    }

    /// Commits a new file in `dir` and returns nothing; for diverging branches.
    pub fn commit_file(&self, dir: &Path, name: &str) {
        std::fs::write(dir.join(name), name).unwrap();
        self.git_in(dir, ["add", name]);
        self.git_in(dir, ["commit", "--quiet", "-m", name]);
    }
}
