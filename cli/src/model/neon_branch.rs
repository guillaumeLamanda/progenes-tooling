//! `db cleanup` inventory: deletable Neon branches crossed with local git
//! branches, worktrees and PRs.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::worktree::one_line;
use crate::config::Config;
use crate::sys::exec::Runner;
use crate::sys::gh::{Gh, PrLookup, PrState};
use crate::sys::git::Git;
use crate::sys::neon::{Neon, NeonBranch, neon_branch_name};
use crate::sys::serde_path;

/// One deletable Neon branch. Deleted by [`NeonBranch::id`] only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NeonBranchRow {
    /// Position in [`NeonInventory::rows`] (valid for this scan only).
    pub id: usize,
    pub branch: NeonBranch,
    /// Local git branch whose Neon name is this branch's name.
    pub git_branch: Option<String>,
    /// Worktree with that git branch checked out.
    #[serde(serialize_with = "serde_path::lossy_opt")]
    pub worktree: Option<PathBuf>,
    /// PR of the git branch (or of the Neon name without the prefix).
    pub pr: PrLookup,
    /// See [`is_orphan`].
    pub orphan: bool,
}

/// Result of [`scan_neon_branches`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NeonInventory {
    /// Archived first, then least recently updated (the bash order).
    pub rows: Vec<NeonBranchRow>,
    /// Non-fatal problems (git or GitHub unreachable…), for stderr.
    pub warnings: Vec<String>,
}

/// Orphan: no local git branch, no worktree, and a PR that is closed,
/// merged or absent. An unknown PR (or unknown git state) is never orphan.
#[must_use]
pub fn is_orphan(git_branch: Option<&str>, worktree: Option<&Path>, pr: &PrLookup) -> bool {
    git_branch.is_none()
        && worktree.is_none()
        && match pr {
            PrLookup::None => true,
            PrLookup::Found(pr) => matches!(pr.state, PrState::Closed | PrState::Merged),
            PrLookup::Unknown => false,
        }
}

/// Archived first, then by `updated_at` ascending (missing first, like jq's `null`).
fn bash_order(a: &NeonBranch, b: &NeonBranch) -> Ordering {
    b.is_archived()
        .cmp(&a.is_archived())
        .then_with(|| a.updated_at.cmp(&b.updated_at))
}

/// Local git state used for cross-links; `None` when git is unavailable.
struct GitState {
    /// Neon name → local branch.
    by_neon_name: HashMap<String, String>,
    /// Branch → worktree path.
    worktrees: HashMap<String, PathBuf>,
}

fn git_state(runner: &dyn Runner, cwd: &Path, prefix: &str) -> anyhow::Result<GitState> {
    let git = Git::new(runner, cwd);
    let worktrees = git
        .worktrees()?
        .into_iter()
        .filter_map(|e| e.branch.map(|b| (b, e.path)))
        .collect();
    let by_neon_name = git
        .local_branches()?
        .into_iter()
        .map(|b| (neon_branch_name(prefix, &b), b))
        .collect();
    Ok(GitState {
        by_neon_name,
        worktrees,
    })
}

/// Lists the deletable Neon branches of the configured project and crosses
/// them with the repository at `cwd` (best effort: git or GitHub failures
/// become warnings, and rows stay non-orphan).
///
/// # Errors
///
/// When `NEON_PROJECT_ID` is not set or the Neon branch list cannot be read.
pub fn scan_neon_branches(
    runner: &dyn Runner,
    cwd: &Path,
    config: &Config,
) -> anyhow::Result<NeonInventory> {
    let project = config.require_neon_project()?;
    let mut branches: Vec<NeonBranch> = Neon::new(runner)
        .branches(project)?
        .into_iter()
        .filter(NeonBranch::is_deletable)
        .collect();
    branches.sort_by(bash_order);
    let mut warnings = Vec::new();
    let prefix = config.db_branch_prefix.as_str();

    let git = match git_state(runner, cwd, prefix) {
        Ok(state) => Some(state),
        Err(err) => {
            warnings.push(format!(
                "Git unavailable; branches and worktrees unknown. ({})",
                one_line(&format!("{err:#}"))
            ));
            None
        }
    };

    // PR head per row: the linked git branch, else the name without the prefix.
    let heads: Vec<Option<String>> = branches
        .iter()
        .map(|b| {
            let linked = git
                .as_ref()
                .and_then(|g| g.by_neon_name.get(&b.name).cloned());
            linked.or_else(|| {
                b.name
                    .strip_prefix(prefix)
                    .filter(|h| !h.is_empty())
                    .map(str::to_owned)
            })
        })
        .collect();
    let wanted: Vec<String> = heads.iter().flatten().cloned().collect();
    let gh = Gh::new(runner, cwd);
    let prs = if wanted.is_empty() {
        None
    } else {
        match gh.repo_view() {
            Ok(repo) => {
                let prs = gh.pull_requests(&repo, &wanted);
                if let Some(error) = &prs.error {
                    warnings.push(format!(
                        "PR lookup failed; status is unknown: {}",
                        one_line(error)
                    ));
                }
                Some(prs)
            }
            Err(err) => {
                warnings.push(format!(
                    "GitHub unavailable; PR status will be unknown. ({})",
                    one_line(&format!("{err:#}"))
                ));
                None
            }
        }
    };

    let rows = branches
        .into_iter()
        .zip(heads)
        .enumerate()
        .map(|(id, (branch, head))| {
            let git_branch = git
                .as_ref()
                .and_then(|g| g.by_neon_name.get(&branch.name).cloned());
            let worktree = git.as_ref().and_then(|g| {
                git_branch
                    .as_ref()
                    .and_then(|b| g.worktrees.get(b).cloned())
            });
            let pr = match (&head, &prs) {
                (Some(head), Some(prs)) => prs.get(head).clone(),
                _ => PrLookup::Unknown,
            };
            let orphan =
                git.is_some() && is_orphan(git_branch.as_deref(), worktree.as_deref(), &pr);
            NeonBranchRow {
                id,
                branch,
                git_branch,
                worktree,
                pr,
                orphan,
            }
        })
        .collect();
    Ok(NeonInventory { rows, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::gh::PullRequest;

    fn pr(state: PrState) -> PrLookup {
        PrLookup::Found(PullRequest {
            number: 1,
            state,
            head_oid: String::new(),
            updated_at: String::new(),
            url: String::new(),
            title: String::new(),
        })
    }

    #[test]
    fn orphan_rule() {
        let wt = Path::new("/w");
        assert!(is_orphan(None, None, &PrLookup::None));
        assert!(is_orphan(None, None, &pr(PrState::Merged)));
        assert!(is_orphan(None, None, &pr(PrState::Closed)));
        assert!(!is_orphan(None, None, &pr(PrState::Open)));
        assert!(!is_orphan(None, None, &PrLookup::Unknown));
        assert!(!is_orphan(Some("feat"), None, &PrLookup::None));
        assert!(!is_orphan(None, Some(wt), &PrLookup::None));
    }

    fn nb(name: &str, state: &str, updated: Option<&str>) -> NeonBranch {
        NeonBranch {
            id: format!("br-{name}"),
            name: name.into(),
            parent_id: None,
            default: false,
            protected: false,
            state: state.into(),
            created_at: None,
            updated_at: updated.map(Into::into),
        }
    }

    #[test]
    fn archived_first_then_oldest() {
        let mut v = [
            nb("a", "ready", Some("2026-03-01")),
            nb("b", "archived", Some("2026-05-01")),
            nb("c", "ready", Some("2026-01-01")),
            nb("d", "archived", Some("2026-02-01")),
            nb("e", "ready", None),
        ];
        v.sort_by(bash_order);
        let names: Vec<_> = v.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["d", "b", "e", "c", "a"]);
    }
}
