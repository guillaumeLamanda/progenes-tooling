//! `db cleanup` deletion plan and executor.
//!
//! The plan is the selected [`NeonBranchRow`]s (copies taken at review time)
//! and the confirmation they need. Execution re-reads the Neon branch list
//! once, right before the first deletion, then deletes **by ID**, refusing a
//! branch whose ID is gone or that became default/protected.

use std::time::Duration;

use crate::execute::neon_retry::{Sleeper, delete_neon_branch};
use crate::model::neon_branch::NeonBranchRow;
use crate::model::risk::Confirmation;
use crate::sys::gh::{PrLookup, PrState};
use crate::sys::neon::{Neon, NeonBranch};

/// Phrase to type when a selected branch may still be in use.
pub const IN_USE_PHRASE: &str = "delete in use";

/// Why deleting `row` needs care: a local git branch, a worktree, an open
/// PR, or links that could not be checked. Empty for an orphan.
#[must_use]
pub fn row_warnings(row: &NeonBranchRow) -> Vec<String> {
    let mut warnings = Vec::new();
    if let Some(branch) = &row.git_branch {
        warnings.push(format!("local git branch {branch} still exists"));
    }
    if let Some(path) = &row.worktree {
        warnings.push(format!("worktree {} still uses it", path.to_string_lossy()));
    }
    match &row.pr {
        PrLookup::Found(pr) if pr.state == PrState::Open => {
            warnings.push(format!("PR #{} is open", pr.number));
        }
        PrLookup::Unknown => warnings.push("PR status unknown (GitHub unavailable)".to_owned()),
        _ => {}
    }
    if warnings.is_empty() && !row.orphan {
        // Not orphan without any visible link: git could not be read.
        warnings.push("local git branches unknown (git unavailable)".to_owned());
    }
    warnings
}

/// Whether `row` is linked to local work or an open PR: a local git branch,
/// a worktree, or an open PR.
#[must_use]
pub fn in_use(row: &NeonBranchRow) -> bool {
    row.git_branch.is_some()
        || row.worktree.is_some()
        || matches!(&row.pr, PrLookup::Found(pr) if pr.state == PrState::Open)
}

/// Whether `o` in the TUI (and `--orphans`) selects `row`.
#[must_use]
pub fn picked_by_orphans(row: &NeonBranchRow) -> bool {
    row.orphan
}

/// Whether `A` in the TUI (and `--archived`) selects `row`.
#[must_use]
pub fn picked_by_archived(row: &NeonBranchRow) -> bool {
    row.branch.is_archived()
}

/// Confirmation for deleting `rows`: `y` when every branch is an orphan, or
/// archived and not [`in_use`]; otherwise [`IN_USE_PHRASE`] (in use, or
/// links unknown on a live branch). `None` for an empty selection.
#[must_use]
pub fn confirmation(rows: &[NeonBranchRow]) -> Confirmation {
    if rows.is_empty() {
        Confirmation::None
    } else if rows
        .iter()
        .all(|row| row.orphan || (row.branch.is_archived() && !in_use(row)))
    {
        Confirmation::Yes
    } else {
        Confirmation::Phrase(IN_USE_PHRASE)
    }
}

/// Branches to delete, in inventory order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeonPlan {
    pub rows: Vec<NeonBranchRow>,
    pub confirmation: Confirmation,
}

impl NeonPlan {
    #[must_use]
    pub fn new(rows: Vec<NeonBranchRow>) -> Self {
        let confirmation = confirmation(&rows);
        Self { rows, confirmation }
    }
}

/// Progress of [`execute`], in order. `id` is the row id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NeonEvent {
    Started {
        id: usize,
        name: String,
        branch_id: String,
    },
    Refused {
        id: usize,
        reason: String,
    },
    Deleted {
        id: usize,
        branch_id: String,
    },
    Failed {
        id: usize,
        branch_id: String,
        error: String,
    },
    /// The project is locked; attempt `attempt` of `max` starts after `delay`.
    Retrying {
        id: usize,
        branch_id: String,
        attempt: u32,
        max: u32,
        delay: Duration,
    },
}

/// Final report of [`execute`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NeonReport {
    pub deleted: usize,
    /// Refused or failed.
    pub failed: usize,
    /// Not started because `stop` returned `true`.
    pub not_run: usize,
}

/// Why the current Neon state refuses deleting `row`, if it does.
fn refusal(row: &NeonBranchRow, current: &[NeonBranch]) -> Option<String> {
    match current.iter().find(|b| b.id == row.branch.id) {
        None => Some(format!("{} no longer exists", row.branch.id)),
        Some(branch) if !branch.is_deletable() => Some(format!(
            "{} became the default or a protected branch",
            row.branch.id
        )),
        Some(_) => None,
    }
}

/// Deletes the branches of `plan` by ID, after re-reading the branch list.
/// Continues after a failure; `stop` is checked before each branch. A
/// deletion refused because the project is locked is retried
/// ([`delete_neon_branch`], waits through `sleep`).
pub fn execute(
    plan: &NeonPlan,
    neon: &Neon<'_>,
    project: &str,
    sleep: &Sleeper<'_>,
    reporter: &mut dyn FnMut(NeonEvent),
    stop: &dyn Fn() -> bool,
) -> NeonReport {
    let mut report = NeonReport::default();
    let current = neon
        .branches(project)
        .map_err(|err| format!("cannot re-read Neon branches: {err:#}"));
    for (index, row) in plan.rows.iter().enumerate() {
        if stop() {
            report.not_run = plan.rows.len() - index;
            break;
        }
        let id = row.id;
        let branch_id = row.branch.id.clone();
        reporter(NeonEvent::Started {
            id,
            name: row.branch.name.clone(),
            branch_id: branch_id.clone(),
        });
        let refused = match &current {
            Ok(current) => refusal(row, current),
            Err(err) => Some(err.clone()),
        };
        if let Some(reason) = refused {
            report.failed += 1;
            reporter(NeonEvent::Refused { id, reason });
            continue;
        }
        let deleted = delete_neon_branch(neon, project, &branch_id, sleep, &mut |retry| {
            reporter(NeonEvent::Retrying {
                id,
                branch_id: branch_id.clone(),
                attempt: retry.attempt,
                max: retry.max,
                delay: retry.delay,
            });
        });
        match deleted {
            Ok(()) => {
                report.deleted += 1;
                reporter(NeonEvent::Deleted { id, branch_id });
            }
            Err(err) => {
                report.failed += 1;
                reporter(NeonEvent::Failed {
                    id,
                    branch_id,
                    error: format!("{err:#}"),
                });
            }
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::exec::{FakeRunner, Output};
    use crate::sys::gh::PullRequest;

    fn no_sleep(_: Duration) {}

    pub(crate) fn nb(id: &str, state: &str) -> NeonBranch {
        NeonBranch {
            id: id.into(),
            name: format!("preview/{id}"),
            parent_id: None,
            default: false,
            protected: false,
            state: state.into(),
            created_at: None,
            updated_at: None,
        }
    }

    fn row(id: usize, branch: NeonBranch, orphan: bool) -> NeonBranchRow {
        NeonBranchRow {
            id,
            branch,
            git_branch: None,
            worktree: None,
            pr: PrLookup::None,
            orphan,
        }
    }

    fn open_pr() -> PrLookup {
        PrLookup::Found(PullRequest {
            number: 4,
            state: PrState::Open,
            head_oid: String::new(),
            updated_at: String::new(),
            url: String::new(),
            title: String::new(),
        })
    }

    #[test]
    fn confirmation_rule() {
        let orphan = row(0, nb("a", "ready"), true);
        let archived_unknown = {
            let mut r = row(1, nb("b", "archived"), false);
            r.pr = PrLookup::Unknown;
            r
        };
        let mut local = row(2, nb("c", "ready"), false);
        local.git_branch = Some("c".into());
        let mut archived_open = row(3, nb("d", "archived"), false);
        archived_open.pr = open_pr();
        let mut unknown = row(4, nb("e", "ready"), false);
        unknown.pr = PrLookup::Unknown;

        assert_eq!(confirmation(&[]), Confirmation::None);
        assert_eq!(
            confirmation(&[orphan.clone(), archived_unknown.clone()]),
            Confirmation::Yes
        );
        for other in [local, archived_open, unknown] {
            assert_eq!(
                confirmation(&[orphan.clone(), other.clone()]),
                Confirmation::Phrase(IN_USE_PHRASE),
                "{other:?}"
            );
        }
    }

    #[test]
    fn warnings_name_each_link() {
        let mut r = row(0, nb("a", "ready"), false);
        r.git_branch = Some("feat/a".into());
        r.worktree = Some("/w/a".into());
        r.pr = open_pr();
        assert_eq!(
            row_warnings(&r),
            [
                "local git branch feat/a still exists",
                "worktree /w/a still uses it",
                "PR #4 is open"
            ]
        );
        assert_eq!(
            row_warnings(&row(0, nb("a", "ready"), true)),
            Vec::<String>::new()
        );
        assert_eq!(
            row_warnings(&row(0, nb("a", "ready"), false)),
            ["local git branches unknown (git unavailable)"]
        );
    }

    fn list(branches: &[NeonBranch]) -> String {
        serde_json::Value::Array(
            branches
                .iter()
                .map(|b| {
                    serde_json::json!({
                        "id": b.id, "name": b.name, "protected": b.protected,
                        "default": b.default, "current_state": b.state
                    })
                })
                .collect(),
        )
        .to_string()
    }

    const LIST: [&str; 7] = [
        "neon",
        "branches",
        "list",
        "--project-id",
        "p",
        "--output",
        "json",
    ];

    #[test]
    fn executes_by_id_refusing_gone_and_protected_and_continuing() {
        let fake = FakeRunner::new();
        let mut protected = nb("b", "ready");
        protected.protected = true;
        fake.on(
            LIST,
            Output::ok(list(&[nb("a", "ready"), protected, nb("d", "ready")])),
        );
        fake.on(
            ["neon", "branches", "delete", "a", "--project-id", "p"],
            Output::failure(1, "neon: boom"),
        );
        fake.on_prefix(["neon", "branches", "delete"], Output::ok(""));
        let plan = NeonPlan::new(vec![
            row(0, nb("a", "ready"), true),
            row(1, nb("b", "ready"), true),
            row(2, nb("c", "ready"), true),
            row(3, nb("d", "ready"), true),
        ]);
        let mut events = Vec::new();
        let report = execute(
            &plan,
            &Neon::new(&fake),
            "p",
            &no_sleep,
            &mut |e| events.push(e),
            &|| false,
        );
        assert_eq!(
            report,
            NeonReport {
                deleted: 1,
                failed: 3,
                not_run: 0
            }
        );
        let deletes: Vec<String> = fake
            .call_lines()
            .into_iter()
            .filter(|l| l.starts_with("neon branches delete"))
            .collect();
        assert_eq!(
            deletes,
            [
                "neon branches delete a --project-id p",
                "neon branches delete d --project-id p"
            ]
        );
        assert!(events.contains(&NeonEvent::Refused {
            id: 1,
            reason: "b became the default or a protected branch".into()
        }));
        assert!(events.contains(&NeonEvent::Refused {
            id: 2,
            reason: "c no longer exists".into()
        }));
        assert!(
            matches!(&events[1], NeonEvent::Failed { error, .. } if error.contains("neon: boom"))
        );
        fake.assert_no_unexpected();
    }

    #[test]
    fn list_failure_refuses_everything_and_stop_is_checked_between_items() {
        let fake = FakeRunner::new();
        fake.on(LIST, Output::failure(1, "neon: unauthorized"));
        let plan = NeonPlan::new(vec![
            row(0, nb("a", "ready"), true),
            row(1, nb("b", "ready"), true),
        ]);
        let report = execute(
            &plan,
            &Neon::new(&fake),
            "p",
            &no_sleep,
            &mut |_| {},
            &|| false,
        );
        assert_eq!(report.failed, 2);
        assert_eq!(fake.calls().len(), 1, "no delete");

        let fake = FakeRunner::new();
        fake.on(
            LIST,
            Output::ok(list(&[nb("a", "ready"), nb("b", "ready")])),
        );
        fake.on_prefix(["neon", "branches", "delete"], Output::ok(""));
        let started = std::cell::Cell::new(0);
        let report = execute(
            &plan,
            &Neon::new(&fake),
            "p",
            &no_sleep,
            &mut |e| {
                if matches!(e, NeonEvent::Started { .. }) {
                    started.set(started.get() + 1);
                }
            },
            &|| started.get() >= 1,
        );
        assert_eq!(
            report,
            NeonReport {
                deleted: 1,
                failed: 0,
                not_run: 1
            }
        );
    }

    #[test]
    fn locked_deletions_are_retried_through_the_shared_retry() {
        let fake = FakeRunner::new();
        fake.on(LIST, Output::ok(list(&[nb("a", "ready")])));
        let delete = ["neon", "branches", "delete", "a", "--project-id", "p"];
        let locked = || Output::failure(1, "ERROR: Request failed with status code 423");
        fake.on_once(delete, locked())
            .on_once(delete, locked())
            .on(delete, Output::ok(""));
        let plan = NeonPlan::new(vec![row(0, nb("a", "ready"), true)]);
        let slept = std::sync::Mutex::new(Vec::new());
        let sleep = |d: Duration| slept.lock().unwrap().push(d);
        let mut events = Vec::new();
        let report = execute(
            &plan,
            &Neon::new(&fake),
            "p",
            &sleep,
            &mut |e| events.push(e),
            &|| false,
        );
        assert_eq!(report.deleted, 1);
        let retries: Vec<u32> = events
            .iter()
            .filter_map(|e| match e {
                NeonEvent::Retrying {
                    attempt, max: 5, ..
                } => Some(*attempt),
                _ => None,
            })
            .collect();
        assert_eq!(retries, [2, 3]);
        assert_eq!(
            *slept.lock().unwrap(),
            [Duration::from_secs(1), Duration::from_secs(2)]
        );
    }
}
