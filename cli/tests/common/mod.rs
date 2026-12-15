//! Shared fixtures: isolated git runner and temporary repositories.

#![allow(dead_code)] // Each integration test crate uses a subset.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use progenes_cli::sys::exec::{Cmd, FakeRunner, Output, RealRunner, Runner};
use tempfile::TempDir;

/// [`RealRunner`] that isolates git from the user's config and from any
/// `GIT_*` variables inherited from a hook, like the former `tests/worktree-cleanup.sh`.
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

/// Routes `git` to [`IsolatedRunner`] (real temporary repositories) and every
/// other program to a [`FakeRunner`]. `gh api graphql` calls are answered
/// from [`MixedRunner::set_pr`] when GitHub is marked available.
#[derive(Default)]
pub struct MixedRunner {
    pub fake: FakeRunner,
    /// Branch → `(number, STATE, headRefOid)`.
    prs: Mutex<HashMap<String, (u64, String, String)>>,
    github: Mutex<bool>,
}

impl MixedRunner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes `gh repo view` answer `progenes/phoenix` (default branch `main`)
    /// and `gh api graphql` answer from the registered PRs.
    pub fn github_available(&self) {
        *self.github.lock().unwrap() = true;
        self.fake.on(
            [
                "gh",
                "repo",
                "view",
                "--json",
                "nameWithOwner,defaultBranchRef",
            ],
            Output::ok(
                r#"{"defaultBranchRef":{"name":"main"},"nameWithOwner":"progenes/phoenix"}"#,
            ),
        );
    }

    /// Makes `gh repo view` fail.
    pub fn github_down(&self) {
        self.fake.on(
            [
                "gh",
                "repo",
                "view",
                "--json",
                "nameWithOwner,defaultBranchRef",
            ],
            Output::failure(1, "gh: not logged in"),
        );
    }

    pub fn set_pr(&self, branch: &str, number: u64, state: &str, head: &str) {
        self.prs.lock().unwrap().insert(
            branch.to_owned(),
            (number, state.to_owned(), head.to_owned()),
        );
    }

    /// `neon branches list --project-id proj --output json` answers `json`.
    pub fn neon_branches(&self, json: &str) {
        self.fake.on(
            [
                "neon",
                "branches",
                "list",
                "--project-id",
                "proj",
                "--output",
                "json",
            ],
            Output::ok(json),
        );
    }

    fn graphql(&self, cmd: &Cmd) -> Output {
        let prs = self.prs.lock().unwrap();
        let mut repository = serde_json::Map::new();
        for arg in cmd.get_args() {
            let arg = arg.to_string_lossy();
            let Some((key, branch)) = arg.split_once('=') else {
                continue;
            };
            let Some(index) = key.strip_prefix('h') else {
                continue;
            };
            let nodes: Vec<serde_json::Value> = prs
                .get(branch)
                .map(|(number, state, head)| {
                    serde_json::json!({
                        "number": number, "state": state, "headRefOid": head,
                        "isCrossRepository": false, "updatedAt": "2026-12-01T00:00:00Z",
                        "url": format!("https://github.com/progenes/phoenix/pull/{number}"),
                        "title": branch,
                    })
                })
                .into_iter()
                .collect();
            repository.insert(format!("b{index}"), serde_json::json!({ "nodes": nodes }));
        }
        Output::ok(serde_json::json!({ "data": { "repository": repository } }).to_string())
    }
}

impl Runner for MixedRunner {
    fn run(&self, cmd: &Cmd) -> anyhow::Result<Output> {
        if cmd.program() == "git" {
            return IsolatedRunner.run(cmd);
        }
        let is_graphql = cmd.program() == "gh"
            && cmd.get_args().get(..2) == Some(&["api".into(), "graphql".into()]);
        if is_graphql && *self.github.lock().unwrap() {
            return Ok(self.graphql(cmd));
        }
        self.fake.run(cmd)
    }
}

impl TestRepo {
    /// `git rev-parse <rev>` in `dir`.
    pub fn rev(&self, dir: &Path, rev: &str) -> String {
        self.git_in(dir, ["rev-parse", rev])
            .stdout_str()
            .trim()
            .to_owned()
    }

    /// Whether git still lists a worktree at `path`.
    pub fn has_worktree(&self, path: &Path) -> bool {
        let out = self.git(["worktree", "list", "--porcelain", "-z"]);
        progenes_cli::sys::git::parse_worktree_porcelain(&out.stdout)
            .iter()
            .any(|e| e.path == path)
    }

    pub fn has_branch(&self, name: &str) -> bool {
        let cmd = Cmd::new("git").arg("-C").arg(&self.repo).args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{name}"),
        ]);
        self.runner.run(&cmd).unwrap().success()
    }
}
