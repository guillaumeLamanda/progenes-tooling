//! Typed `git` client over a [`Runner`]. Every call is `git -C <dir> …`.
//!
//! Read queries that git answers with "no" through a non-zero exit (no
//! upstream, not in a worktree, branch missing) return `Ok(None)`/`Ok(false)`;
//! `Err` means git could not be run or failed unexpectedly. Mutations return
//! `Err` with git's stderr.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, anyhow, bail};
use serde::Serialize;

use super::exec::{Cmd, Output, Runner};

/// One record of `git worktree list --porcelain -z`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    /// Commit checked out; `None` for a bare entry.
    pub head: Option<String>,
    /// Branch name without `refs/heads/`; `None` when detached or bare.
    pub branch: Option<String>,
    pub detached: bool,
    pub bare: bool,
    /// Lock reason; `Some("")` when locked without a reason.
    pub locked: Option<String>,
    /// Why git considers it prunable (e.g. its directory is gone).
    pub prunable: Option<String>,
    /// First entry: the main checkout (or the bare repository).
    pub is_primary: bool,
}

/// Working-tree state from `git status`.
///
/// JSON: `{"state": "clean"}`, `{"state": "dirty", "files": […]}`, `{"state": "unreadable"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "files", rename_all = "lowercase")]
pub enum FileStatus {
    Clean,
    /// Modified, staged, deleted, conflicted or untracked files.
    Dirty(Vec<ChangedFile>),
    /// `git status` failed (missing directory, corrupt worktree…).
    Unreadable,
}

/// One `git status --porcelain=v1` entry. Paths serialize lossily as UTF-8.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedFile {
    /// Two-letter `XY` code, e.g. ` M`, `??`, `R `.
    pub code: String,
    /// Path relative to the worktree root (destination for renames and copies).
    #[serde(serialize_with = "super::serde_path::lossy")]
    pub path: PathBuf,
    /// Source path of a rename or copy.
    #[serde(serialize_with = "super::serde_path::lossy_opt")]
    pub orig_path: Option<PathBuf>,
}

/// A commit's identity for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitInfo {
    pub sha: String,
    /// Committer date, seconds since the epoch.
    pub unix_time: i64,
    pub subject: String,
}

/// `git` bound to a repository directory (any of its worktrees).
///
/// Holds `&dyn Runner` rather than a generic so inventory, executor and TUI
/// types that embed a `Git` stay non-generic.
#[derive(Clone)]
pub struct Git<'a> {
    runner: &'a dyn Runner,
    repo: PathBuf,
}

impl std::fmt::Debug for Git<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Git")
            .field("repo", &self.repo)
            .finish_non_exhaustive()
    }
}

#[cfg(unix)]
fn os_from_bytes(bytes: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStringExt as _;
    OsString::from_vec(bytes.to_vec())
}

#[cfg(not(unix))]
fn os_from_bytes(bytes: &[u8]) -> OsString {
    OsString::from(String::from_utf8_lossy(bytes).into_owned())
}

fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(os_from_bytes(bytes))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Drops one trailing `\n` (git's line terminator), keeping any other bytes,
/// so a path that itself ends in a newline survives.
fn strip_newline(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"\n").unwrap_or(bytes)
}

fn optional_text(bytes: &[u8]) -> Option<String> {
    let line = text(strip_newline(bytes));
    (!line.is_empty()).then_some(line)
}

/// Parses `git worktree list --porcelain -z`.
///
/// Attributes end with NUL and records with an extra NUL. Unknown attributes
/// are ignored. The first record is marked primary.
pub fn parse_worktree_porcelain(bytes: &[u8]) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut current: Option<WorktreeEntry> = None;
    let finish = |entry: Option<WorktreeEntry>, entries: &mut Vec<WorktreeEntry>| {
        if let Some(mut entry) = entry {
            entry.is_primary = entries.is_empty();
            entries.push(entry);
        }
    };
    for field in bytes.split(|&b| b == 0) {
        if field.is_empty() {
            finish(current.take(), &mut entries);
            continue;
        }
        let (key, value) = match field.iter().position(|&b| b == b' ') {
            Some(i) => (&field[..i], Some(&field[i + 1..])),
            None => (field, None),
        };
        if key == b"worktree" {
            finish(current.take(), &mut entries);
            current = Some(WorktreeEntry {
                path: path_from_bytes(value.unwrap_or_default()),
                ..WorktreeEntry::default()
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        match key {
            b"HEAD" => entry.head = value.map(text),
            b"branch" => {
                entry.branch = value.map(|v| text(v.strip_prefix(b"refs/heads/").unwrap_or(v)));
            }
            b"detached" => entry.detached = true,
            b"bare" => entry.bare = true,
            b"locked" => entry.locked = Some(value.map_or_default(text)),
            b"prunable" => entry.prunable = Some(value.map_or_default(text)),
            _ => {}
        }
    }
    finish(current, &mut entries);
    entries
}

/// Parses `git status --porcelain=v1 -z`. Renames and copies (`R`/`C` in
/// either column) are followed by an extra NUL-terminated source path.
pub fn parse_status_porcelain(bytes: &[u8]) -> Vec<ChangedFile> {
    let mut files = Vec::new();
    let mut fields = bytes.split(|&b| b == 0).filter(|f| !f.is_empty());
    while let Some(field) = fields.next() {
        if field.len() < 4 {
            continue;
        }
        let (code, path) = (&field[..2], &field[3..]);
        let orig_path = if code.iter().any(|c| matches!(c, b'R' | b'C')) {
            fields.next().map(path_from_bytes)
        } else {
            None
        };
        files.push(ChangedFile {
            code: text(code),
            path: path_from_bytes(path),
            orig_path,
        });
    }
    files
}

fn parse_commit(bytes: &[u8]) -> Option<CommitInfo> {
    let mut parts = strip_newline(bytes).splitn(3, |&b| b == 0);
    let sha = text(parts.next()?);
    let unix_time = text(parts.next()?).trim().parse().ok()?;
    let subject = text(parts.next().unwrap_or_default());
    (!sha.is_empty()).then_some(CommitInfo {
        sha,
        unix_time,
        subject,
    })
}

impl<'a> Git<'a> {
    /// A client for the repository containing `repo` (any worktree path works).
    pub fn new(runner: &'a dyn Runner, repo: impl Into<PathBuf>) -> Self {
        Self {
            runner,
            repo: repo.into(),
        }
    }

    /// The directory this client was created for.
    #[must_use]
    pub fn repo(&self) -> &Path {
        &self.repo
    }

    fn cmd<I, S>(dir: &Path, args: I) -> Cmd
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Cmd::new("git").arg("-C").arg(dir).args(args)
    }

    /// Runs and returns the output whatever the exit code.
    fn run(&self, cmd: &Cmd) -> anyhow::Result<Output> {
        self.runner.run(cmd)
    }

    /// Runs and fails on a non-zero exit.
    fn checked(&self, cmd: &Cmd) -> anyhow::Result<Output> {
        self.run(cmd)?.check(cmd)
    }

    /// Maps exit 0 to `true`, 1 to `false`, anything else to an error.
    fn yes_no(&self, cmd: &Cmd) -> anyhow::Result<bool> {
        let out = self.run(cmd)?;
        match out.status {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => out.check(cmd).map(|_| false),
        }
    }

    /// All worktrees, primary first.
    ///
    /// # Errors
    ///
    /// When git cannot be run or `repo` is not in a repository.
    pub fn worktrees(&self) -> anyhow::Result<Vec<WorktreeEntry>> {
        let out = self.checked(&Self::cmd(
            &self.repo,
            ["worktree", "list", "--porcelain", "-z"],
        ))?;
        Ok(parse_worktree_porcelain(&out.stdout))
    }

    /// A client bound to the primary worktree. Use it before removing the
    /// worktree this client is bound to: once that directory is gone, every
    /// `git -C <it>` call fails.
    ///
    /// # Errors
    ///
    /// As [`Git::primary_worktree`].
    pub fn at_primary(&self) -> anyhow::Result<Self> {
        Ok(Self::new(self.runner, self.primary_worktree()?))
    }

    /// The primary worktree (main checkout, or the bare repository directory).
    ///
    /// # Errors
    ///
    /// As [`Git::worktrees`], or when git lists no worktree.
    pub fn primary_worktree(&self) -> anyhow::Result<PathBuf> {
        self.worktrees()?
            .into_iter()
            .next()
            .map(|e| e.path)
            .ok_or_else(|| anyhow!("git worktree list returned no worktree"))
    }

    /// Absolute path of the shared `.git` directory.
    ///
    /// # Errors
    ///
    /// When git cannot be run or `repo` is not in a repository.
    pub fn common_dir(&self) -> anyhow::Result<PathBuf> {
        let out = self.checked(&Self::cmd(
            &self.repo,
            ["rev-parse", "--path-format=absolute", "--git-common-dir"],
        ))?;
        Ok(path_from_bytes(strip_newline(&out.stdout)))
    }

    /// Root of the worktree containing `repo`; `None` outside a worktree
    /// (bare repository, `.git` directory, not a repository).
    ///
    /// # Errors
    ///
    /// Only when git cannot be run.
    pub fn toplevel(&self) -> anyhow::Result<Option<PathBuf>> {
        let out = self.run(&Self::cmd(&self.repo, ["rev-parse", "--show-toplevel"]))?;
        let path = strip_newline(&out.stdout);
        Ok((out.success() && !path.is_empty()).then(|| path_from_bytes(path)))
    }

    /// Changed and untracked files of the worktree at `path`, submodules included.
    ///
    /// # Errors
    ///
    /// Only when git cannot be run; a failing status is [`FileStatus::Unreadable`].
    pub fn status(&self, path: &Path) -> anyhow::Result<FileStatus> {
        let out = self.run(&Self::cmd(
            path,
            [
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ],
        ))?;
        if !out.success() {
            return Ok(FileStatus::Unreadable);
        }
        let files = parse_status_porcelain(&out.stdout);
        Ok(if files.is_empty() {
            FileStatus::Clean
        } else {
            FileStatus::Dirty(files)
        })
    }

    /// `(ahead, behind)` of `HEAD` at `path` against its `@{upstream}`;
    /// `None` without an upstream (or when the upstream ref is gone).
    ///
    /// # Errors
    ///
    /// When git cannot be run or prints an unexpected count.
    pub fn ahead_behind(&self, path: &Path) -> anyhow::Result<Option<(u32, u32)>> {
        let cmd = Self::cmd(
            path,
            ["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
        );
        let out = self.run(&cmd)?;
        if !out.success() {
            return Ok(None);
        }
        let line = out.stdout_str();
        let mut counts = line.split_whitespace().map(str::parse::<u32>);
        match (counts.next(), counts.next()) {
            (Some(Ok(ahead)), Some(Ok(behind))) => Ok(Some((ahead, behind))),
            _ => bail!("unexpected output from `{cmd}`: {line:?}"),
        }
    }

    /// Last commit of `rev` (e.g. `HEAD`, a branch) as seen from `dir`;
    /// `None` when `rev` does not resolve (unborn branch, unknown name).
    ///
    /// # Errors
    ///
    /// When git cannot be run.
    pub fn last_commit(&self, dir: &Path, rev: &str) -> anyhow::Result<Option<CommitInfo>> {
        let out = self.run(&Self::cmd(
            dir,
            [
                "log",
                "-1",
                "--no-show-signature",
                "--format=%H%x00%ct%x00%s",
                "--end-of-options",
                rev,
                "--",
            ],
        ))?;
        Ok(if out.success() {
            parse_commit(&out.stdout)
        } else {
            None
        })
    }

    /// Default branch of `origin` from `refs/remotes/origin/HEAD`, without
    /// the `origin/` prefix; `None` when that symbolic ref is not set.
    ///
    /// # Errors
    ///
    /// When git cannot be run.
    pub fn default_branch(&self) -> anyhow::Result<Option<String>> {
        let out = self.run(&Self::cmd(
            &self.repo,
            [
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ],
        ))?;
        if !out.success() {
            return Ok(None);
        }
        Ok(optional_text(&out.stdout).map(|name| {
            name.strip_prefix("origin/")
                .map(str::to_owned)
                .unwrap_or(name)
        }))
    }

    /// Branch checked out at `path`; `None` when detached.
    ///
    /// # Errors
    ///
    /// When git cannot be run or `path` is not a worktree.
    pub fn current_branch(&self, path: &Path) -> anyhow::Result<Option<String>> {
        let out = self.checked(&Self::cmd(path, ["branch", "--show-current"]))?;
        Ok(optional_text(&out.stdout))
    }

    /// Whether the local branch `refs/heads/<name>` exists.
    ///
    /// # Errors
    ///
    /// When git cannot be run or fails for another reason than "missing".
    pub fn branch_exists(&self, name: &str) -> anyhow::Result<bool> {
        self.yes_no(&Self::cmd(
            &self.repo,
            [
                OsStr::new("show-ref"),
                OsStr::new("--verify"),
                OsStr::new("--quiet"),
                OsStr::new(&format!("refs/heads/{name}")),
            ],
        ))
    }

    /// All local branch names, sorted by git.
    ///
    /// # Errors
    ///
    /// When git cannot be run or fails.
    pub fn local_branches(&self) -> anyhow::Result<Vec<String>> {
        let out = self.checked(&Self::cmd(
            &self.repo,
            ["for-each-ref", "--format=%(refname)", "refs/heads/"],
        ))?;
        Ok(out
            .stdout_str()
            .lines()
            .filter_map(|l| l.strip_prefix("refs/heads/"))
            .map(str::to_owned)
            .collect())
    }

    /// Whether `branch` is an ancestor of (fully merged into) `into`.
    ///
    /// # Errors
    ///
    /// When git cannot be run or either revision does not resolve.
    pub fn is_merged(&self, branch: &str, into: &str) -> anyhow::Result<bool> {
        self.yes_no(&Self::cmd(
            &self.repo,
            [
                "merge-base",
                "--is-ancestor",
                "--end-of-options",
                branch,
                into,
            ],
        ))
    }

    /// `git worktree remove [--force [--force]] -- <path>`, run from the
    /// primary worktree so removing the current worktree works.
    /// `force_level`: 0 clean only, 1 discards changes, 2 also removes a locked
    /// worktree. Values above 2 are treated as 2.
    ///
    /// # Errors
    ///
    /// When git refuses or fails; the error carries its stderr.
    pub fn worktree_remove(&self, path: &Path, force_level: u8) -> anyhow::Result<()> {
        let primary = self.primary_worktree()?;
        let mut args: Vec<&OsStr> = vec![OsStr::new("worktree"), OsStr::new("remove")];
        args.extend(std::iter::repeat_n(
            OsStr::new("--force"),
            usize::from(force_level.min(2)),
        ));
        args.extend([OsStr::new("--"), path.as_os_str()]);
        self.checked(&Self::cmd(&primary, args))
            .with_context(|| format!("cannot remove worktree {}", path.display()))?;
        Ok(())
    }

    /// `git worktree prune`: drops metadata of worktrees whose directory is
    /// gone (locked ones are kept by git).
    ///
    /// # Errors
    ///
    /// When git fails; the error carries its stderr.
    pub fn worktree_prune(&self) -> anyhow::Result<()> {
        self.checked(&Self::cmd(&self.repo, ["worktree", "prune"]))?;
        Ok(())
    }

    /// Deletes the local branch `name` with `-d` (merged only) or `-D`.
    /// Never touches remote branches.
    ///
    /// # Errors
    ///
    /// When git refuses (unmerged with `-d`, checked out somewhere) or fails.
    pub fn branch_delete(&self, name: &str, force: bool) -> anyhow::Result<()> {
        let flag = if force { "-D" } else { "-d" };
        self.checked(&Self::cmd(&self.repo, ["branch", flag, "--", name]))
            .with_context(|| format!("cannot delete branch {name}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::exec::FakeRunner;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn porcelain(records: &[&[&str]]) -> Vec<u8> {
        let mut out = Vec::new();
        for record in records {
            for field in *record {
                out.extend_from_slice(field.as_bytes());
                out.push(0);
            }
            out.push(0);
        }
        out
    }

    #[test]
    fn parses_primary_linked_detached_and_bare() {
        let head = format!("HEAD {SHA}");
        let bytes = porcelain(&[
            &["worktree /repo", &head, "branch refs/heads/main"],
            &["worktree /trees/feat", &head, "branch refs/heads/feat/x"],
            &["worktree /trees/det", &head, "detached"],
        ]);
        let entries = parse_worktree_porcelain(&bytes);
        assert_eq!(entries.len(), 3);
        assert_eq!(
            entries[0],
            WorktreeEntry {
                path: "/repo".into(),
                head: Some(SHA.into()),
                branch: Some("main".into()),
                is_primary: true,
                ..WorktreeEntry::default()
            }
        );
        assert_eq!(entries[1].branch.as_deref(), Some("feat/x"));
        assert!(!entries[1].is_primary);
        assert!(entries[2].detached);
        assert_eq!(entries[2].branch, None);

        let bare = parse_worktree_porcelain(&porcelain(&[&["worktree /repo.git", "bare"]]));
        assert!(bare[0].bare && bare[0].is_primary);
        assert_eq!(bare[0].head, None);
    }

    #[test]
    fn parses_locked_and_prunable_with_and_without_reason() {
        let bytes = porcelain(&[
            &["worktree /repo", "branch refs/heads/main"],
            &["worktree /a", "branch refs/heads/a", "locked"],
            &[
                "worktree /b",
                "branch refs/heads/b",
                "locked on a\nUSB drive",
            ],
            &[
                "worktree /c",
                "branch refs/heads/c",
                "prunable gitdir file points to non-existent location",
            ],
            &["worktree /d", "branch refs/heads/d", "prunable"],
        ]);
        let entries = parse_worktree_porcelain(&bytes);
        assert_eq!(entries[0].locked, None);
        assert_eq!(entries[1].locked.as_deref(), Some(""));
        assert_eq!(entries[2].locked.as_deref(), Some("on a\nUSB drive"));
        assert_eq!(
            entries[3].prunable.as_deref(),
            Some("gitdir file points to non-existent location")
        );
        assert_eq!(entries[4].prunable.as_deref(), Some(""));
        assert_eq!(entries[1].prunable, None);
    }

    #[test]
    fn parses_paths_with_space_tab_newline_and_non_utf8() {
        let mut bytes = porcelain(&[
            &["worktree /repo"],
            &["worktree /t/a b\tc\nd", "branch refs/heads/x"],
            &["worktree /t/ends-with-newline\n"],
        ]);
        bytes.extend_from_slice(b"worktree /t/\xff\0\0");
        let entries = parse_worktree_porcelain(&bytes);
        assert_eq!(entries[1].path, Path::new("/t/a b\tc\nd"));
        assert_eq!(entries[2].path, Path::new("/t/ends-with-newline\n"));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            assert_eq!(entries[3].path.as_os_str().as_bytes(), b"/t/\xff");
        }
    }

    #[test]
    fn parses_without_final_terminator_and_empty_input() {
        assert_eq!(parse_worktree_porcelain(b""), []);
        let entries = parse_worktree_porcelain(b"worktree /repo\0HEAD abc\0");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].head.as_deref(), Some("abc"));
    }

    #[test]
    fn parses_status_entries_and_renames() {
        let bytes = b" M src/a b.rs\0?? new\nfile\0R  to.rs\0from.rs\0A  added\0C  copy\0orig\0";
        let files = parse_status_porcelain(bytes);
        let summary: Vec<_> = files
            .iter()
            .map(|f| (f.code.as_str(), f.path.clone(), f.orig_path.clone()))
            .collect();
        assert_eq!(
            summary,
            [
                (" M", PathBuf::from("src/a b.rs"), None),
                ("??", PathBuf::from("new\nfile"), None),
                ("R ", PathBuf::from("to.rs"), Some(PathBuf::from("from.rs"))),
                ("A ", PathBuf::from("added"), None),
                ("C ", PathBuf::from("copy"), Some(PathBuf::from("orig"))),
            ]
        );
        assert_eq!(parse_status_porcelain(b""), []);
    }

    #[test]
    fn parses_commit_line() {
        let info =
            parse_commit(format!("{SHA}\x001700000000\x00fix: a\x00b\n").as_bytes()).unwrap();
        assert_eq!(info.sha, SHA);
        assert_eq!(info.unix_time, 1_700_000_000);
        assert_eq!(info.subject, "fix: a\0b");
        assert_eq!(parse_commit(b""), None);
    }

    #[test]
    fn commands_use_dash_c_and_map_exit_codes() {
        let fake = FakeRunner::new();
        let repo = Path::new("/r");
        fake.on(
            [
                "git",
                "-C",
                "/r",
                "rev-list",
                "--left-right",
                "--count",
                "HEAD...@{upstream}",
            ],
            Output::ok("2\t5\n"),
        )
        .on(
            [
                "git",
                "-C",
                "/r",
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ],
            Output::ok("origin/develop\n"),
        )
        .on(
            [
                "git",
                "-C",
                "/r",
                "merge-base",
                "--is-ancestor",
                "--end-of-options",
                "a",
                "main",
            ],
            Output::failure(1, ""),
        )
        .on(
            [
                "git",
                "-C",
                "/r",
                "merge-base",
                "--is-ancestor",
                "--end-of-options",
                "zz",
                "main",
            ],
            Output::failure(128, "fatal: Not a valid object name zz"),
        )
        .on(
            [
                "git",
                "-C",
                "/missing",
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ],
            Output::failure(128, "fatal: cannot change to '/missing'"),
        );
        let git = Git::new(&fake, repo);
        assert_eq!(git.ahead_behind(repo).unwrap(), Some((2, 5)));
        assert_eq!(git.default_branch().unwrap().as_deref(), Some("develop"));
        assert!(!git.is_merged("a", "main").unwrap());
        let err = git.is_merged("zz", "main").unwrap_err();
        assert!(err.to_string().contains("Not a valid object name"), "{err}");
        assert_eq!(
            git.status(Path::new("/missing")).unwrap(),
            FileStatus::Unreadable
        );
        fake.assert_no_unexpected();
    }

    #[test]
    fn worktree_remove_runs_from_primary_with_force_flags() {
        let fake = FakeRunner::new();
        fake.on(
            ["git", "-C", "/cur", "worktree", "list", "--porcelain", "-z"],
            Output::ok(porcelain(&[
                &["worktree /main", "branch refs/heads/main"],
                &["worktree /cur", "detached"],
            ])),
        )
        .on_prefix(["git", "-C", "/main", "worktree", "remove"], Output::ok(""));
        let git = Git::new(&fake, Path::new("/cur"));
        git.worktree_remove(Path::new("/cur"), 0).unwrap();
        git.worktree_remove(Path::new("/cur"), 2).unwrap();
        git.worktree_remove(Path::new("/cur"), 9).unwrap();
        let removes: Vec<_> = fake
            .call_lines()
            .into_iter()
            .filter(|l| l.contains("remove"))
            .collect();
        assert_eq!(
            removes,
            [
                "git -C /main worktree remove -- /cur",
                "git -C /main worktree remove --force --force -- /cur",
                "git -C /main worktree remove --force --force -- /cur",
            ]
        );
    }
}
