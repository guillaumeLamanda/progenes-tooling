//! Worktree removal risks and the confirmation each one requires (the risk
//! table of `cli/PLAN.md`).
//!
//! A worktree can carry several risks at once. The confirmation for a set is
//! the one of its **most severe** risk; the review screen lists every risk.

use std::collections::BTreeSet;
use std::fmt;

use serde::Serialize;

use crate::sys::gh::{PrLookup, PrState};
use crate::sys::git::FileStatus;

/// One reason a worktree removal needs care. Ordered by severity, lowest
/// first: `Prunable` (informational) < `Unmerged` < `DefaultBranch` < `Dirty`
/// < `Locked` < `Current` < `Primary` (never removable).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Risk {
    /// Its directory is gone; removal only drops git's metadata.
    Prunable,
    /// No merged PR whose head is the local HEAD (or merge state unknown).
    Unmerged,
    /// On `main`, `master` or the repository's default branch.
    DefaultBranch,
    /// Changed or untracked files, or a status git could not read.
    Dirty,
    /// `git worktree lock`ed.
    Locked,
    /// Contains the current working directory.
    Current,
    /// The main checkout: never removable.
    Primary,
}

/// What the user must do to confirm a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "phrase", rename_all = "lowercase")]
pub enum Confirmation {
    /// Nothing to run: no confirmation.
    None,
    /// `y/N`.
    Yes,
    /// Type this exact phrase.
    Phrase(&'static str),
}

impl Risk {
    /// Every risk, by increasing severity.
    pub const ALL: [Self; 7] = [
        Self::Prunable,
        Self::Unmerged,
        Self::DefaultBranch,
        Self::Dirty,
        Self::Locked,
        Self::Current,
        Self::Primary,
    ];

    /// Kebab-case label, as in the PLAN table and the JSON output.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prunable => "prunable",
            Self::Unmerged => "unmerged",
            Self::DefaultBranch => "default-branch",
            Self::Dirty => "dirty",
            Self::Locked => "locked",
            Self::Current => "current",
            Self::Primary => "primary",
        }
    }

    /// Confirmation this risk alone requires. `Primary` is never selectable;
    /// it maps to [`Confirmation::None`].
    #[must_use]
    pub fn confirmation(self) -> Confirmation {
        match self {
            Self::Prunable => Confirmation::Yes,
            Self::Unmerged => Confirmation::Phrase("remove unmerged"),
            Self::DefaultBranch => Confirmation::Phrase("remove default"),
            Self::Dirty => Confirmation::Phrase("discard changes"),
            Self::Locked => Confirmation::Phrase("remove locked"),
            Self::Current => Confirmation::Phrase("remove current"),
            Self::Primary => Confirmation::None,
        }
    }
}

impl fmt::Display for Risk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The risks of one worktree. Empty means `safe`. Serializes as a sorted
/// list of labels.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct RiskSet(BTreeSet<Risk>);

impl RiskSet {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, risk: Risk) {
        self.0.insert(risk);
    }

    #[must_use]
    pub fn contains(&self, risk: Risk) -> bool {
        self.0.contains(&risk)
    }

    /// No risk at all.
    #[must_use]
    pub fn is_safe(&self) -> bool {
        self.0.is_empty()
    }

    /// Risks by increasing severity.
    pub fn iter(&self) -> impl Iterator<Item = Risk> + '_ {
        self.0.iter().copied()
    }

    /// The most severe risk, `None` when safe.
    #[must_use]
    pub fn most_severe(&self) -> Option<Risk> {
        self.0.last().copied()
    }

    /// Whether every risk of `self` is also in `other`.
    #[must_use]
    pub fn is_subset(&self, other: &Self) -> bool {
        self.0.is_subset(&other.0)
    }

    /// Adds every risk of `other`.
    pub fn extend(&mut self, other: &Self) {
        self.0.extend(other.iter());
    }

    /// Confirmation of the most severe risk; `y` when safe or prunable only.
    #[must_use]
    pub fn confirmation(&self) -> Confirmation {
        self.most_severe()
            .map_or(Confirmation::Yes, Risk::confirmation)
    }

    /// `safe`, or labels joined by `,` (increasing severity).
    #[must_use]
    pub fn label(&self) -> String {
        if self.is_safe() {
            return "safe".to_owned();
        }
        self.iter().map(Risk::as_str).collect::<Vec<_>>().join(",")
    }
}

impl FromIterator<Risk> for RiskSet {
    fn from_iter<T: IntoIterator<Item = Risk>>(iter: T) -> Self {
        Self(iter.into_iter().collect())
    }
}

/// The facts risk classification needs, independent of how they were gathered.
#[allow(clippy::struct_excessive_bools)] // Independent yes/no facts, not a state machine.
#[derive(Debug, Clone, Copy)]
pub struct RiskFacts<'a> {
    pub is_primary: bool,
    pub is_current: bool,
    pub is_default_branch: bool,
    pub locked: bool,
    pub prunable: bool,
    pub files: &'a FileStatus,
    /// Commit checked out (`None`: bare or unknown).
    pub head: Option<&'a str>,
    /// Whether the worktree is on a branch (not detached).
    pub has_branch: bool,
    /// Branch merged into the default branch (`git merge-base --is-ancestor`);
    /// `None` when unknown. Ignored when detached.
    pub branch_merged: Option<bool>,
    pub pr: &'a PrLookup,
}

/// Classifies a worktree.
///
/// - `Unmerged`: no `Found` merged PR whose head equals the local HEAD (`None`,
///   `Unknown`, open, closed and `merged*` all count), or the branch's merge
///   state is unknown. A matching merged PR with a branch that git does not see
///   as merged (squash merge) is **not** unmerged: the PR holds every commit.
/// - `Dirty`: changed files, or an unreadable status; not for a prunable
///   worktree, whose directory is gone (nothing left to lose).
#[must_use]
pub fn classify(f: &RiskFacts<'_>) -> RiskSet {
    let mut risks = RiskSet::new();
    if f.is_primary {
        risks.insert(Risk::Primary);
    }
    if f.is_current {
        risks.insert(Risk::Current);
    }
    if f.locked {
        risks.insert(Risk::Locked);
    }
    if f.prunable {
        risks.insert(Risk::Prunable);
    } else if !matches!(f.files, FileStatus::Clean) {
        risks.insert(Risk::Dirty);
    }
    if f.is_default_branch {
        risks.insert(Risk::DefaultBranch);
    }
    let merged_pr_matches = match f.pr {
        PrLookup::Found(pr) => pr.state == PrState::Merged && pr.matches_head(f.head.unwrap_or("")),
        PrLookup::None | PrLookup::Unknown => false,
    };
    let merge_state_unknown = f.has_branch && f.branch_merged.is_none();
    if !merged_pr_matches || merge_state_unknown {
        risks.insert(Risk::Unmerged);
    }
    risks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::gh::PullRequest;
    use crate::sys::git::ChangedFile;

    const HEAD: &str = "abc";

    fn pr(state: PrState, head: &str) -> PrLookup {
        PrLookup::Found(PullRequest {
            number: 1,
            state,
            head_oid: head.into(),
            updated_at: String::new(),
            url: String::new(),
            title: String::new(),
        })
    }

    fn dirty() -> FileStatus {
        FileStatus::Dirty(vec![ChangedFile {
            code: "??".into(),
            path: "x".into(),
            orig_path: None,
        }])
    }

    /// A safe worktree: clean, merged PR matching HEAD, branch merged.
    fn safe<'a>(files: &'a FileStatus, pr: &'a PrLookup) -> RiskFacts<'a> {
        RiskFacts {
            is_primary: false,
            is_current: false,
            is_default_branch: false,
            locked: false,
            prunable: false,
            files,
            head: Some(HEAD),
            has_branch: true,
            branch_merged: Some(true),
            pr,
        }
    }

    fn set(risks: &[Risk]) -> RiskSet {
        risks.iter().copied().collect()
    }

    #[test]
    fn safe_row() {
        let (files, p) = (FileStatus::Clean, pr(PrState::Merged, HEAD));
        let risks = classify(&safe(&files, &p));
        assert!(risks.is_safe());
        assert_eq!(risks.label(), "safe");
        assert_eq!(risks.confirmation(), Confirmation::Yes);
    }

    #[test]
    fn unmerged_rows() {
        let files = FileStatus::Clean;
        for p in [
            PrLookup::None,
            PrLookup::Unknown,
            pr(PrState::Open, HEAD),
            pr(PrState::Closed, HEAD),
            pr(PrState::Merged, "other"), // merged*
        ] {
            let risks = classify(&safe(&files, &p));
            assert_eq!(risks, set(&[Risk::Unmerged]), "{p:?}");
            assert_eq!(
                risks.confirmation(),
                Confirmation::Phrase("remove unmerged")
            );
        }
        // Merge state unknown counts as unmerged even with a matching PR.
        let p = pr(PrState::Merged, HEAD);
        let mut f = safe(&files, &p);
        f.branch_merged = None;
        assert_eq!(classify(&f), set(&[Risk::Unmerged]));
        // Squash merge: matching merged PR, branch not an ancestor: not unmerged.
        f.branch_merged = Some(false);
        assert!(classify(&f).is_safe());
        // Detached: the merge state of a branch does not apply.
        f.has_branch = false;
        f.branch_merged = None;
        assert!(classify(&f).is_safe());
        // No HEAD never matches.
        f.head = None;
        assert_eq!(classify(&f), set(&[Risk::Unmerged]));
    }

    #[test]
    fn dirty_and_unreadable_rows() {
        let p = pr(PrState::Merged, HEAD);
        for files in [dirty(), FileStatus::Unreadable] {
            let risks = classify(&safe(&files, &p));
            assert_eq!(risks, set(&[Risk::Dirty]));
            assert_eq!(
                risks.confirmation(),
                Confirmation::Phrase("discard changes")
            );
        }
    }

    #[test]
    fn locked_prunable_default_current_primary_rows() {
        let p = pr(PrState::Merged, HEAD);
        let clean = FileStatus::Clean;
        let gone = FileStatus::Unreadable;

        let mut f = safe(&clean, &p);
        f.locked = true;
        assert_eq!(
            classify(&f).confirmation(),
            Confirmation::Phrase("remove locked")
        );

        let mut f = safe(&gone, &p);
        f.prunable = true;
        let risks = classify(&f);
        assert_eq!(
            risks,
            set(&[Risk::Prunable]),
            "unreadable but gone: not dirty"
        );
        assert_eq!(risks.confirmation(), Confirmation::Yes);

        let mut f = safe(&clean, &p);
        f.is_default_branch = true;
        assert_eq!(
            classify(&f).confirmation(),
            Confirmation::Phrase("remove default")
        );

        let mut f = safe(&clean, &p);
        f.is_current = true;
        assert_eq!(
            classify(&f).confirmation(),
            Confirmation::Phrase("remove current")
        );

        let mut f = safe(&clean, &p);
        f.is_primary = true;
        assert_eq!(classify(&f), set(&[Risk::Primary]));
        assert_eq!(classify(&f).confirmation(), Confirmation::None);
    }

    #[test]
    fn combined_risks_require_the_most_severe_phrase() {
        let p = PrLookup::None;
        let files = dirty();
        let mut f = safe(&files, &p);
        f.locked = true;
        f.is_default_branch = true;
        let risks = classify(&f);
        assert_eq!(
            risks,
            set(&[
                Risk::Unmerged,
                Risk::DefaultBranch,
                Risk::Dirty,
                Risk::Locked
            ])
        );
        assert_eq!(risks.label(), "unmerged,default-branch,dirty,locked");
        assert_eq!(risks.most_severe(), Some(Risk::Locked));
        assert_eq!(risks.confirmation(), Confirmation::Phrase("remove locked"));

        f.is_current = true;
        assert_eq!(
            classify(&f).confirmation(),
            Confirmation::Phrase("remove current")
        );

        let unmerged_prunable = set(&[Risk::Prunable, Risk::Unmerged]);
        assert_eq!(
            unmerged_prunable.confirmation(),
            Confirmation::Phrase("remove unmerged")
        );
    }

    #[test]
    fn severity_order_and_subset() {
        let mut sorted = Risk::ALL;
        sorted.sort();
        assert_eq!(sorted, Risk::ALL);
        assert!(set(&[Risk::Dirty]).is_subset(&set(&[Risk::Dirty, Risk::Unmerged])));
        assert!(!set(&[Risk::Locked]).is_subset(&set(&[Risk::Dirty])));
        assert_eq!(
            serde_json::to_string(&set(&[Risk::DefaultBranch, Risk::Unmerged])).unwrap(),
            r#"["unmerged","default-branch"]"#
        );
    }
}
