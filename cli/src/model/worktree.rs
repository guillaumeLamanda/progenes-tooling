//! Worktree inventory: git worktrees crossed with PRs and linked Neon branches.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::Serialize;

use super::default_branch;
use super::risk::{RiskFacts, RiskSet, classify};
use crate::config::Config;
use crate::sys::exec::Runner;
use crate::sys::gh::{Gh, PrLookup};
use crate::sys::git::{CommitInfo, FileStatus, Git, WorktreeEntry};
use crate::sys::neon::{Neon, NeonBranch, neon_branch_name};
use crate::sys::serde_path;

/// Commits ahead of and behind the upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AheadBehind {
    pub ahead: u32,
    pub behind: u32,
}

/// The Neon branch linked to a worktree's git branch.
///
/// JSON: `{"kind": "not_configured" | "no_branch" | "unknown" | "missing" | "exists", …}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NeonLink {
    /// `NEON_PROJECT_ID` is not set.
    NotConfigured,
    /// Detached worktree: no git branch, so no Neon branch name.
    NoBranch,
    /// The Neon branch list could not be read.
    Unknown { error: String },
    /// No Neon branch has the expected name.
    Missing { name: String },
    /// The linked branch.
    Exists { branch: NeonBranch },
}

/// One worktree with everything the cleanup UI shows and the plan needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorktreeRow {
    /// Position in [`WorktreeInventory::rows`] (valid for this scan only).
    pub id: usize,
    #[serde(serialize_with = "serde_path::lossy")]
    pub path: PathBuf,
    /// `None` when detached (or bare).
    pub branch: Option<String>,
    pub head: Option<String>,
    pub files: FileStatus,
    pub ahead_behind: Option<AheadBehind>,
    pub last_commit: Option<CommitInfo>,
    /// Lock reason (`Some("")` when locked without a reason).
    pub locked: Option<String>,
    /// Why git considers it prunable (directory gone).
    pub prunable: Option<String>,
    pub is_primary: bool,
    pub is_current: bool,
    pub is_default_branch: bool,
    /// Branch merged into the default branch; `None` when detached or unknown.
    pub branch_merged: Option<bool>,
    pub pr: PrLookup,
    pub neon: NeonLink,
    pub risks: RiskSet,
}

impl WorktreeRow {
    /// Recomputes [`WorktreeRow::risks`] from the other fields.
    #[must_use]
    pub fn compute_risks(&self) -> RiskSet {
        classify(&RiskFacts {
            is_primary: self.is_primary,
            is_current: self.is_current,
            is_default_branch: self.is_default_branch,
            locked: self.locked.is_some(),
            prunable: self.prunable.is_some(),
            files: &self.files,
            head: self.head.as_deref(),
            has_branch: self.branch.is_some(),
            branch_merged: self.branch_merged,
            pr: &self.pr,
        })
    }
}

/// Result of [`scan_worktrees`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorktreeInventory {
    /// Sorted: primary, then current, then by branch name, detached last
    /// (ties by path). `rows[i].id == i`.
    pub rows: Vec<WorktreeRow>,
    #[serde(serialize_with = "serde_path::lossy")]
    pub primary: PathBuf,
    /// Default branch (GitHub, else `origin/HEAD`); `main`/`master` always
    /// count as default too.
    pub default_branch: Option<String>,
    /// Non-fatal problems (GitHub or Neon unreachable…), for stderr.
    pub warnings: Vec<String>,
}

impl WorktreeInventory {
    #[must_use]
    pub fn row(&self, id: usize) -> Option<&WorktreeRow> {
        self.rows.get(id)
    }
}

/// Whether `branch` counts as a default branch.
#[must_use]
pub fn is_default_branch(branch: &str, default: Option<&str>) -> bool {
    branch == "main" || branch == "master" || Some(branch) == default
}

/// Local, per-worktree facts read from git (no network).
pub(crate) struct LocalFacts {
    pub files: FileStatus,
    pub ahead_behind: Option<AheadBehind>,
}

/// Status and ahead/behind of one worktree. Bare and prunable entries are
/// not inspected (their files are [`FileStatus::Unreadable`]).
pub(crate) fn local_facts(git: &Git<'_>, entry: &WorktreeEntry) -> anyhow::Result<LocalFacts> {
    if entry.bare || entry.prunable.is_some() {
        return Ok(LocalFacts {
            files: FileStatus::Unreadable,
            ahead_behind: None,
        });
    }
    Ok(LocalFacts {
        files: git.status(&entry.path)?,
        ahead_behind: git
            .ahead_behind(&entry.path)
            .ok()
            .flatten()
            .map(|(ahead, behind)| AheadBehind { ahead, behind }),
    })
}

fn sort_key_cmp(a: &WorktreeRow, b: &WorktreeRow) -> Ordering {
    b.is_primary
        .cmp(&a.is_primary)
        .then(b.is_current.cmp(&a.is_current))
        .then_with(|| match (&a.branch, &b.branch) {
            (Some(x), Some(y)) => x.cmp(y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
        .then_with(|| a.path.cmp(&b.path))
}

/// The Neon link of `branch` given the (possibly failed) Neon branch list;
/// `None` list: Neon not configured.
fn neon_link(
    branch: Option<&str>,
    neon_branches: Option<&Result<Vec<NeonBranch>, String>>,
    prefix: &str,
) -> NeonLink {
    match (branch, neon_branches) {
        (_, None) => NeonLink::NotConfigured,
        (None, Some(_)) => NeonLink::NoBranch,
        (Some(_), Some(Err(error))) => NeonLink::Unknown {
            error: error.clone(),
        },
        (Some(branch), Some(Ok(list))) => {
            let name = neon_branch_name(prefix, branch);
            match list.iter().find(|b| b.name == name) {
                Some(b) => NeonLink::Exists { branch: b.clone() },
                None => NeonLink::Missing { name },
            }
        }
    }
}

/// Scans the worktrees of the repository containing `cwd`.
///
/// Calls: `git worktree list`, `git rev-parse --show-toplevel`, one
/// `gh repo view`, one batched PR lookup, one `neon branches list` (when
/// configured), and per worktree `git status`, `rev-list`, `log`, `merge-base`.
/// GitHub and Neon failures become warnings (PRs `Unknown`, Neon `Unknown`).
///
/// # Errors
///
/// When git cannot list the worktrees (not in a repository).
pub fn scan_worktrees(
    runner: &dyn Runner,
    cwd: &Path,
    config: &Config,
) -> anyhow::Result<WorktreeInventory> {
    let git = Git::new(runner, cwd);
    let entries = git.worktrees().context("Run inside a Git repository")?;
    let primary = entries
        .first()
        .map(|e| e.path.clone())
        .context("git worktree list returned no worktree")?;
    let gitp = Git::new(runner, &primary);
    let current = git.toplevel()?;
    let mut warnings = Vec::new();

    let gh = Gh::new(runner, cwd);
    let repo = match gh.repo_view() {
        Ok(repo) => Some(repo),
        Err(err) => {
            warnings.push(format!(
                "GitHub unavailable; PR status will be unknown. ({})",
                one_line(&format!("{err:#}"))
            ));
            None
        }
    };
    let default = default_branch::resolve(repo.as_ref(), &gitp)?;
    warnings.extend(default.warnings);
    let default_branch = default.name;

    let branches: Vec<String> = entries.iter().filter_map(|e| e.branch.clone()).collect();
    let prs = repo.as_ref().map(|repo| gh.pull_requests(repo, &branches));
    if let Some(error) = prs.as_ref().and_then(|p| p.error.as_ref()) {
        warnings.push(format!(
            "PR lookup failed; status is unknown: {}",
            one_line(error)
        ));
    }

    let neon_branches = config.neon_project_id.as_deref().map(|project| {
        Neon::new(runner).branches(project).map_err(|err| {
            let msg = one_line(&format!("{err:#}"));
            warnings.push(format!(
                "Neon unavailable; linked branches unknown. ({msg})"
            ));
            msg
        })
    });

    let mut rows = Vec::with_capacity(entries.len());
    for entry in &entries {
        let LocalFacts {
            files,
            ahead_behind,
        } = local_facts(&gitp, entry)?;
        let last_commit = match &entry.head {
            Some(head) => gitp.last_commit(&primary, head)?,
            None => None,
        };
        let branch_merged = match (&entry.branch, &default_branch) {
            (Some(branch), Some(default)) => gitp.is_merged(branch, default).ok(),
            _ => None,
        };
        let pr = match (&entry.branch, &prs) {
            (Some(branch), Some(prs)) => prs.get(branch).clone(),
            _ => PrLookup::Unknown,
        };
        let neon = neon_link(
            entry.branch.as_deref(),
            neon_branches.as_ref(),
            &config.db_branch_prefix,
        );
        let mut row = WorktreeRow {
            id: 0,
            path: entry.path.clone(),
            branch: entry.branch.clone(),
            head: entry.head.clone(),
            files,
            ahead_behind,
            last_commit,
            locked: entry.locked.clone(),
            prunable: entry.prunable.clone(),
            is_primary: entry.is_primary,
            is_current: current.as_deref() == Some(entry.path.as_path()),
            is_default_branch: entry
                .branch
                .as_deref()
                .is_some_and(|b| is_default_branch(b, default_branch.as_deref())),
            branch_merged,
            pr,
            neon,
            risks: RiskSet::new(),
        };
        row.risks = row.compute_risks();
        rows.push(row);
    }
    rows.sort_by(sort_key_cmp);
    for (i, row) in rows.iter_mut().enumerate() {
        row.id = i;
    }
    Ok(WorktreeInventory {
        rows,
        primary,
        default_branch,
        warnings,
    })
}

/// Joins lines with `; ` so a multi-line error fits a warning line.
pub(crate) fn one_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(branch: Option<&str>, path: &str) -> WorktreeRow {
        WorktreeRow {
            id: 0,
            path: path.into(),
            branch: branch.map(Into::into),
            head: None,
            files: FileStatus::Clean,
            ahead_behind: None,
            last_commit: None,
            locked: None,
            prunable: None,
            is_primary: false,
            is_current: false,
            is_default_branch: false,
            branch_merged: None,
            pr: PrLookup::Unknown,
            neon: NeonLink::NotConfigured,
            risks: RiskSet::new(),
        }
    }

    #[test]
    fn sorts_primary_current_branch_then_detached() {
        let mut rows = [
            row(None, "/b"),
            row(Some("zeta"), "/z"),
            row(None, "/a"),
            row(Some("alpha"), "/x"),
            WorktreeRow {
                is_current: true,
                ..row(Some("zzz"), "/c")
            },
            WorktreeRow {
                is_primary: true,
                ..row(Some("main"), "/p")
            },
        ];
        rows.sort_by(sort_key_cmp);
        let paths: Vec<_> = rows.iter().map(|r| r.path.to_str().unwrap()).collect();
        assert_eq!(paths, ["/p", "/c", "/x", "/z", "/a", "/b"]);
    }

    #[test]
    fn default_branch_rule() {
        assert!(is_default_branch("main", None));
        assert!(is_default_branch("master", Some("develop")));
        assert!(is_default_branch("develop", Some("develop")));
        assert!(!is_default_branch("feat", Some("develop")));
    }

    #[test]
    fn one_line_joins() {
        assert_eq!(one_line("a\n\n  b \nc"), "a; b; c");
    }

    #[test]
    fn neon_link_json() {
        assert_eq!(
            serde_json::to_string(&NeonLink::Missing { name: "p/x".into() }).unwrap(),
            r#"{"kind":"missing","name":"p/x"}"#
        );
        assert_eq!(
            serde_json::to_string(&NeonLink::NotConfigured).unwrap(),
            r#"{"kind":"not_configured"}"#
        );
    }
}
