//! Selection + per-row options → ordered actions and the confirmation they
//! require. Pure: no I/O, everything comes from the inventory.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Serialize;

use crate::model::risk::{Confirmation, Risk, RiskSet};
use crate::model::worktree::{NeonLink, WorktreeInventory, WorktreeRow};
use crate::sys::serde_path;

/// Per-row options of the cleanup UI. Both default to `true` (D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RowOptions {
    pub delete_branch: bool,
    pub delete_neon: bool,
}

impl Default for RowOptions {
    fn default() -> Self {
        Self {
            delete_branch: true,
            delete_neon: true,
        }
    }
}

/// A selected row (by [`WorktreeRow::id`]) and its options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub id: usize,
    pub options: RowOptions,
}

impl Selection {
    /// `id` with default options.
    #[must_use]
    pub fn new(id: usize) -> Self {
        Self {
            id,
            options: RowOptions::default(),
        }
    }
}

/// One mutation, run in item order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    /// `git worktree remove` with `force` × `--force` (0 clean, 1 dirty, 2 locked).
    /// Also removes a prunable worktree (directory gone) at force 0.
    RemoveWorktree {
        #[serde(serialize_with = "serde_path::lossy")]
        path: PathBuf,
        force: u8,
    },
    /// `git branch -d` (`force: false`) or `-D`.
    DeleteBranch { name: String, force: bool },
    /// `neon branches delete <id>`.
    DeleteNeonBranch { id: String, name: String },
}

/// What a [`Skipped`] entry is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipTarget {
    Worktree,
    Branch,
    NeonBranch,
}

/// Something selected (or implied by the options) that the plan will not do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub id: usize,
    pub target: SkipTarget,
    pub reason: String,
}

/// The actions for one worktree, with the row as it was at selection time
/// (the executor re-checks against it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanItem {
    pub row: WorktreeRow,
    pub options: RowOptions,
    /// Worktree, then local branch, then Neon branch.
    pub actions: Vec<Action>,
}

/// Result of [`build_plan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Plan {
    /// Inventory order, except the current worktree last.
    pub items: Vec<PlanItem>,
    /// Union of the items' risks (the review lists every one).
    pub risks: RiskSet,
    /// Confirmation of the most severe risk; `y` when safe or prunable only;
    /// `None` when there is nothing to do.
    pub confirmation: Confirmation,
    pub skipped: Vec<Skipped>,
}

/// Force level for `git worktree remove`: 2 when locked, 1 when dirty, else 0.
#[must_use]
pub fn force_level(risks: &RiskSet) -> u8 {
    if risks.contains(Risk::Locked) {
        2
    } else {
        u8::from(risks.contains(Risk::Dirty))
    }
}

/// Why the branch of `row` must be kept, if it must.
fn branch_keep_reason(
    inv: &WorktreeInventory,
    row: &WorktreeRow,
    removed: &BTreeSet<usize>,
) -> Option<String> {
    let Some(branch) = &row.branch else {
        return Some("detached HEAD: no branch".to_owned());
    };
    if row.is_default_branch {
        return Some(format!("{branch} is the default branch"));
    }
    inv.rows
        .iter()
        .find(|r| r.id != row.id && !removed.contains(&r.id) && r.branch.as_ref() == Some(branch))
        .map(|other| {
            format!(
                "{branch} is checked out in {}",
                other.path.to_string_lossy()
            )
        })
}

/// Builds the plan for `selection` over `inv`.
///
/// Rules: unknown ids and the primary worktree are skipped; duplicate ids
/// count once. The local branch is deleted (`-d` when merged into the default
/// branch, `-D` otherwise or when unknown) unless detached, a default branch,
/// or checked out by a worktree that stays. The Neon branch is deleted, by ID,
/// only when it exists, is deletable, and its git branch is not kept for one of
/// those reasons. When several removed worktrees share a branch, its deletions
/// go with the last of them.
#[must_use]
pub fn build_plan(inv: &WorktreeInventory, selection: &[Selection]) -> Plan {
    let mut skipped = Vec::new();
    let mut chosen: Vec<(&WorktreeRow, RowOptions)> = Vec::new();
    let mut seen = BTreeSet::new();
    for sel in selection {
        if !seen.insert(sel.id) {
            continue;
        }
        match inv.row(sel.id) {
            None => skipped.push(Skipped {
                id: sel.id,
                target: SkipTarget::Worktree,
                reason: "unknown worktree".to_owned(),
            }),
            Some(row) if row.is_primary => skipped.push(Skipped {
                id: sel.id,
                target: SkipTarget::Worktree,
                reason: "the main checkout cannot be removed".to_owned(),
            }),
            Some(row) => chosen.push((row, sel.options)),
        }
    }
    // Inventory order, current worktree last.
    chosen.sort_by_key(|(row, _)| (row.is_current, row.id));
    let removed: BTreeSet<usize> = chosen.iter().map(|(row, _)| row.id).collect();

    let mut items = Vec::with_capacity(chosen.len());
    let mut risks = RiskSet::new();
    for (pos, &(row, options)) in chosen.iter().enumerate() {
        risks.extend(&row.risks);
        let mut actions = vec![Action::RemoveWorktree {
            path: row.path.clone(),
            force: force_level(&row.risks),
        }];
        let keep = branch_keep_reason(inv, row, &removed);
        let later_same_branch = row.branch.is_some()
            && chosen[pos + 1..]
                .iter()
                .any(|(other, _)| other.branch == row.branch);
        let skip = |target, reason: String, skipped: &mut Vec<Skipped>| {
            skipped.push(Skipped {
                id: row.id,
                target,
                reason,
            });
        };

        if options.delete_branch {
            match (&keep, &row.branch) {
                (Some(reason), _) => skip(SkipTarget::Branch, reason.clone(), &mut skipped),
                (None, Some(_)) if later_same_branch => {}
                (None, Some(name)) => actions.push(Action::DeleteBranch {
                    name: name.clone(),
                    force: row.branch_merged != Some(true),
                }),
                (None, None) => {}
            }
        }

        if options.delete_neon && !later_same_branch {
            let neon_skip = match (&row.neon, &keep) {
                (NeonLink::NotConfigured, _) => Some("Neon is not configured".to_owned()),
                (NeonLink::NoBranch, _) => None, // already explained by the branch
                (NeonLink::Unknown { error }, _) => Some(format!("Neon branches unknown: {error}")),
                (NeonLink::Missing { name }, _) => Some(format!("no Neon branch {name}")),
                (NeonLink::Exists { branch }, _) if !branch.is_deletable() => Some(format!(
                    "Neon branch {} is default, protected or main",
                    branch.name
                )),
                (NeonLink::Exists { .. }, Some(reason)) => Some(reason.clone()),
                (NeonLink::Exists { branch }, None) => {
                    actions.push(Action::DeleteNeonBranch {
                        id: branch.id.clone(),
                        name: branch.name.clone(),
                    });
                    None
                }
            };
            if let Some(reason) = neon_skip {
                skip(SkipTarget::NeonBranch, reason, &mut skipped);
            }
        }

        items.push(PlanItem {
            row: row.clone(),
            options,
            actions,
        });
    }
    let confirmation = if items.is_empty() {
        Confirmation::None
    } else {
        risks.confirmation()
    };
    Plan {
        items,
        risks,
        confirmation,
        skipped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::gh::PrLookup;
    use crate::sys::git::FileStatus;
    use crate::sys::neon::NeonBranch;

    fn neon(name: &str) -> NeonLink {
        NeonLink::Exists {
            branch: NeonBranch {
                id: format!("br-{name}"),
                name: format!("preview/{name}"),
                parent_id: None,
                default: false,
                protected: false,
                state: "ready".into(),
                created_at: None,
                updated_at: None,
            },
        }
    }

    fn row(id: usize, branch: Option<&str>, risks: &[Risk]) -> WorktreeRow {
        WorktreeRow {
            id,
            path: format!("/wt/{id}").into(),
            branch: branch.map(Into::into),
            head: Some("abc".into()),
            files: FileStatus::Clean,
            ahead_behind: None,
            last_commit: None,
            locked: None,
            prunable: None,
            is_primary: risks.contains(&Risk::Primary),
            is_current: risks.contains(&Risk::Current),
            is_default_branch: risks.contains(&Risk::DefaultBranch),
            branch_merged: Some(true),
            pr: PrLookup::Unknown,
            neon: branch.map_or(NeonLink::NoBranch, neon),
            risks: risks.iter().copied().collect(),
        }
    }

    fn inv(rows: Vec<WorktreeRow>) -> WorktreeInventory {
        WorktreeInventory {
            rows,
            primary: "/wt/0".into(),
            default_branch: Some("main".into()),
            warnings: Vec::new(),
        }
    }

    fn base() -> WorktreeInventory {
        inv(vec![
            row(0, Some("main"), &[Risk::Primary, Risk::DefaultBranch]),
            row(1, Some("safe"), &[]),
            row(2, Some("dirty"), &[Risk::Dirty, Risk::Unmerged]),
            row(3, Some("locked"), &[Risk::Locked, Risk::Dirty]),
            row(4, None, &[Risk::Unmerged]),
            row(5, Some("gone"), &[Risk::Prunable]),
        ])
    }

    fn sel(ids: &[usize]) -> Vec<Selection> {
        ids.iter().copied().map(Selection::new).collect()
    }

    #[test]
    fn safe_row_with_defaults() {
        let plan = build_plan(&base(), &sel(&[1]));
        assert_eq!(plan.confirmation, Confirmation::Yes);
        assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
        assert_eq!(
            plan.items[0].actions,
            [
                Action::RemoveWorktree {
                    path: "/wt/1".into(),
                    force: 0
                },
                Action::DeleteBranch {
                    name: "safe".into(),
                    force: false
                },
                Action::DeleteNeonBranch {
                    id: "br-safe".into(),
                    name: "preview/safe".into()
                },
            ]
        );
    }

    #[test]
    fn force_levels_and_most_severe_confirmation() {
        let plan = build_plan(&base(), &sel(&[2, 3]));
        let forces: Vec<_> = plan
            .items
            .iter()
            .map(|i| match &i.actions[0] {
                Action::RemoveWorktree { force, .. } => *force,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(forces, [1, 2]);
        assert_eq!(plan.confirmation, Confirmation::Phrase("remove locked"));
        assert_eq!(plan.risks.label(), "unmerged,dirty,locked");
    }

    #[test]
    fn prunable_is_removed_at_force_zero_with_y() {
        let plan = build_plan(&base(), &sel(&[5]));
        assert_eq!(plan.confirmation, Confirmation::Yes);
        assert_eq!(
            plan.items[0].actions[0],
            Action::RemoveWorktree {
                path: "/wt/5".into(),
                force: 0
            }
        );
    }

    #[test]
    fn primary_and_unknown_ids_are_skipped() {
        let plan = build_plan(&base(), &sel(&[0, 99, 1, 1]));
        assert_eq!(plan.items.len(), 1);
        let skipped: Vec<_> = plan.skipped.iter().map(|s| (s.id, s.target)).collect();
        assert_eq!(
            skipped,
            [(0, SkipTarget::Worktree), (99, SkipTarget::Worktree)]
        );
        let empty = build_plan(&base(), &sel(&[0]));
        assert_eq!(empty.items, []);
        assert_eq!(empty.confirmation, Confirmation::None);
    }

    #[test]
    fn detached_keeps_no_branch() {
        let plan = build_plan(&base(), &sel(&[4]));
        assert_eq!(plan.items[0].actions.len(), 1);
        assert_eq!(plan.skipped.len(), 1);
        assert_eq!(plan.skipped[0].target, SkipTarget::Branch);
        assert!(plan.skipped[0].reason.contains("detached"));
        assert_eq!(plan.confirmation, Confirmation::Phrase("remove unmerged"));
    }

    #[test]
    fn default_branch_is_never_deleted() {
        let mut i = base();
        i.rows.push(row(6, Some("master"), &[Risk::DefaultBranch]));
        let plan = build_plan(&i, &sel(&[6]));
        assert_eq!(plan.items[0].actions.len(), 1);
        let targets: Vec<_> = plan.skipped.iter().map(|s| s.target).collect();
        assert_eq!(targets, [SkipTarget::Branch, SkipTarget::NeonBranch]);
        assert_eq!(plan.confirmation, Confirmation::Phrase("remove default"));
    }

    #[test]
    fn branch_checked_out_in_a_remaining_worktree_is_kept() {
        let mut i = base();
        i.rows.push(row(6, Some("safe"), &[]));
        let plan = build_plan(&i, &sel(&[1]));
        assert_eq!(plan.items[0].actions.len(), 1);
        assert!(plan.skipped.iter().all(|s| s.reason.contains("/wt/6")));
        assert_eq!(plan.skipped.len(), 2);
    }

    #[test]
    fn shared_branch_removed_twice_is_deleted_once_with_the_last() {
        let mut i = base();
        i.rows.push(row(6, Some("safe"), &[]));
        let plan = build_plan(&i, &sel(&[6, 1]));
        assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
        assert_eq!(plan.items[0].row.id, 1);
        assert_eq!(plan.items[0].actions.len(), 1);
        assert_eq!(plan.items[1].actions.len(), 3);
    }

    #[test]
    fn options_and_force_delete() {
        let mut i = base();
        i.rows[1].branch_merged = Some(false);
        i.rows[2].branch_merged = None;
        let plan = build_plan(
            &i,
            &[
                Selection::new(1),
                Selection {
                    id: 2,
                    options: RowOptions {
                        delete_branch: true,
                        delete_neon: false,
                    },
                },
            ],
        );
        assert_eq!(
            plan.items[0].actions[1],
            Action::DeleteBranch {
                name: "safe".into(),
                force: true
            }
        );
        assert_eq!(plan.items[1].actions.len(), 2);
        assert!(matches!(
            plan.items[1].actions[1],
            Action::DeleteBranch { force: true, .. }
        ));

        let keep_all = build_plan(
            &i,
            &[Selection {
                id: 1,
                options: RowOptions {
                    delete_branch: false,
                    delete_neon: false,
                },
            }],
        );
        assert_eq!(keep_all.items[0].actions.len(), 1);
        assert_eq!(keep_all.skipped, []);
    }

    #[test]
    fn neon_skip_reasons() {
        let mut i = base();
        i.rows[1].neon = NeonLink::NotConfigured;
        i.rows[2].neon = NeonLink::Missing {
            name: "preview/dirty".into(),
        };
        i.rows[3].neon = NeonLink::Unknown {
            error: "boom".into(),
        };
        if let NeonLink::Exists { branch } = &mut i.rows[5].neon {
            branch.protected = true;
        }
        let plan = build_plan(&i, &sel(&[1, 2, 3, 5]));
        assert!(plan.items.iter().all(|it| it.actions.len() == 2));
        let reasons: Vec<_> = plan.skipped.iter().map(|s| s.reason.as_str()).collect();
        assert_eq!(
            reasons,
            [
                "Neon is not configured",
                "no Neon branch preview/dirty",
                "Neon branches unknown: boom",
                "Neon branch preview/gone is default, protected or main",
            ]
        );
    }

    #[test]
    fn current_goes_last() {
        let mut i = base();
        i.rows.push(row(6, Some("cur"), &[Risk::Current]));
        let plan = build_plan(&i, &sel(&[6, 2, 1]));
        let ids: Vec<_> = plan.items.iter().map(|it| it.row.id).collect();
        assert_eq!(ids, [1, 2, 6]);
        assert_eq!(plan.confirmation, Confirmation::Phrase("remove current"));
    }
}
