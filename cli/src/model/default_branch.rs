//! The repository's default branch, read the same way by every command that
//! needs it (`worktree cleanup`, `db delete`, `db reset`).
//!
//! Order: GitHub's `defaultBranchRef` first, then `refs/remotes/origin/HEAD`.
//! GitHub is the source of truth; `origin/HEAD` is a local copy written at
//! clone time that `git fetch` never refreshes, so it goes stale when the
//! default branch is renamed or changed, and is missing in a repository that
//! was `git init`-ed then given a remote. When both are known and disagree,
//! the GitHub value wins and a warning suggests `git remote set-head origin --auto`.

use std::path::Path;

use crate::sys::exec::Runner;
use crate::sys::gh::{Gh, RepoInfo};
use crate::sys::git::Git;

/// The default branch and the warnings met while reading it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DefaultBranch {
    /// `None` when neither GitHub nor `origin/HEAD` names one.
    pub name: Option<String>,
    /// One line each, for stderr (and the `warnings` of JSON documents).
    pub warnings: Vec<String>,
}

/// Resolves the default branch from GitHub's answer (`github`: the result
/// of `gh repo view`, `None` when it failed) and `origin/HEAD` read by `git`.
///
/// # Errors
///
/// When git cannot be run.
pub fn resolve(github: Option<&RepoInfo>, git: &Git<'_>) -> anyhow::Result<DefaultBranch> {
    let origin_head = git.default_branch()?;
    let github = github.and_then(|r| r.default_branch.clone());
    let mut warnings = Vec::new();
    if let (Some(gh), Some(local)) = (&github, &origin_head)
        && gh != local
    {
        warnings.push(format!(
            "origin/HEAD points to {local} but the GitHub default branch is {gh}; using {gh}. \
             Run `git remote set-head origin --auto` to update origin/HEAD."
        ));
    }
    Ok(DefaultBranch {
        name: github.or(origin_head),
        warnings,
    })
}

/// Runs `gh repo view` from `dir`, then [`resolve`]. A failed `gh` (missing,
/// not authenticated, no GitHub remote) falls back to `origin/HEAD` with a warning.
///
/// # Errors
///
/// When git cannot be run.
pub fn lookup(runner: &dyn Runner, dir: &Path, git: &Git<'_>) -> anyhow::Result<DefaultBranch> {
    let gh = Gh::new(runner, dir);
    match gh.repo_view() {
        Ok(repo) => resolve(Some(&repo), git),
        Err(err) => {
            let mut found = resolve(None, git)?;
            found.warnings.insert(
                0,
                format!(
                    "GitHub unavailable; default branch read from origin/HEAD. ({})",
                    super::worktree::one_line(&format!("{err:#}"))
                ),
            );
            Ok(found)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::exec::{FakeRunner, Output};

    const ORIGIN_HEAD: [&str; 7] = [
        "git",
        "-C",
        "/repo",
        "symbolic-ref",
        "--quiet",
        "--short",
        "refs/remotes/origin/HEAD",
    ];
    const REPO_VIEW: [&str; 5] = [
        "gh",
        "repo",
        "view",
        "--json",
        "nameWithOwner,defaultBranchRef",
    ];
    const NO_WARNING: [String; 0] = [];

    /// What `gh repo view` answers.
    enum GitHub<'a> {
        Down,
        /// An empty repository: `defaultBranchRef: null`.
        Empty,
        Default(&'a str),
    }

    fn run(origin_head: Option<&str>, github: &GitHub<'_>) -> (DefaultBranch, FakeRunner) {
        let fake = FakeRunner::new();
        match origin_head {
            Some(b) => fake.on(ORIGIN_HEAD, Output::ok(format!("origin/{b}\n"))),
            None => fake.on(ORIGIN_HEAD, Output::failure(1, "")),
        };
        let view = |r#ref: &str| {
            Output::ok(format!(
                r#"{{"nameWithOwner":"o/r","defaultBranchRef":{ref}}}"#
            ))
        };
        match github {
            GitHub::Down => fake.on(REPO_VIEW, Output::failure(1, "gh: not logged in")),
            GitHub::Empty => fake.on(REPO_VIEW, view("null")),
            GitHub::Default(b) => fake.on(REPO_VIEW, view(&format!(r#"{{"name":"{b}"}}"#))),
        };
        let found = lookup(&fake, Path::new("/repo"), &Git::new(&fake, "/repo")).unwrap();
        fake.assert_no_unexpected();
        (found, fake)
    }

    #[test]
    fn github_and_origin_head_agree() {
        let (found, _) = run(Some("main"), &GitHub::Default("main"));
        assert_eq!(found.name.as_deref(), Some("main"));
        assert_eq!(found.warnings, NO_WARNING);
    }

    #[test]
    fn github_wins_over_a_stale_origin_head_with_a_warning() {
        let (found, _) = run(Some("master"), &GitHub::Default("main"));
        assert_eq!(found.name.as_deref(), Some("main"));
        assert_eq!(found.warnings.len(), 1);
        assert!(found.warnings[0].contains("origin/HEAD points to master"));
        assert!(found.warnings[0].contains("git remote set-head origin --auto"));
    }

    #[test]
    fn github_alone_without_origin_head() {
        let (found, _) = run(None, &GitHub::Default("develop"));
        assert_eq!(found.name.as_deref(), Some("develop"));
        assert_eq!(found.warnings, NO_WARNING);
    }

    #[test]
    fn origin_head_when_github_is_down() {
        let (found, fake) = run(Some("develop"), &GitHub::Down);
        assert_eq!(found.name.as_deref(), Some("develop"));
        assert_eq!(found.warnings.len(), 1);
        assert!(found.warnings[0].starts_with("GitHub unavailable"));
        assert!(found.warnings[0].contains("not logged in"));
        // gh is asked first.
        assert!(fake.call_lines()[0].starts_with("gh repo view"));
    }

    #[test]
    fn origin_head_when_the_github_repository_is_empty() {
        let (found, _) = run(Some("develop"), &GitHub::Empty);
        assert_eq!(found.name.as_deref(), Some("develop"));
        assert_eq!(found.warnings, NO_WARNING);
    }

    #[test]
    fn none_when_neither_knows() {
        let (found, _) = run(None, &GitHub::Down);
        assert_eq!(found.name, None);
    }
}
