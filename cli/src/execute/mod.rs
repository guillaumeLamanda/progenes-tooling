//! Runs a [`Plan`]: re-checks each worktree, then removes it, its local
//! branch and its Neon branch, reporting progress through [`Event`]s.
//!
//! With [`ExecOptions::jobs`] above 1, worktree removals run in parallel
//! (see [`parallel`]); local branch and Neon deletions always run one at a
//! time. Neon deletions retry while the project is locked ([`neon_retry`]).

pub mod neon_retry;
mod parallel;

use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;

use crate::model::worktree::local_facts;
use crate::plan::{Action, Plan, PlanItem};
use crate::sys::git::Git;
use crate::sys::neon::Neon;
use crate::sys::serde_path;
pub use neon_retry::Sleeper;

/// Default of `worktree cleanup --jobs`.
pub const DEFAULT_JOBS: usize = 4;

/// Progress of [`execute`]. `id` is the row id of the item. The events of
/// one item come in order; with parallel jobs, items interleave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    ItemStarted {
        id: usize,
        path: PathBuf,
    },
    /// The re-check failed: nothing of this item runs.
    Refused {
        id: usize,
        reason: String,
    },
    ActionStarted {
        id: usize,
        action: Action,
    },
    ActionDone {
        id: usize,
        action: Action,
    },
    ActionFailed {
        id: usize,
        action: Action,
        error: String,
    },
    /// Not run because an earlier action of the item failed.
    ActionSkipped {
        id: usize,
        action: Action,
        reason: String,
    },
    /// A Neon deletion failed because the project is locked; attempt
    /// `attempt` of `max` starts after `delay`.
    Retrying {
        id: usize,
        action: Action,
        attempt: u32,
        max: u32,
        delay: Duration,
        error: String,
    },
    ItemFinished {
        id: usize,
        ok: bool,
    },
}

/// Outcome of one action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
pub enum ActionOutcome {
    Done,
    Failed(String),
    Skipped(String),
}

/// Outcome of one plan item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemReport {
    pub id: usize,
    #[serde(serialize_with = "serde_path::lossy")]
    pub path: PathBuf,
    /// Why the re-check refused the item.
    pub refused: Option<String>,
    pub actions: Vec<(Action, ActionOutcome)>,
}

impl ItemReport {
    /// Refused, or at least one action failed or was skipped.
    #[must_use]
    pub fn failed(&self) -> bool {
        self.refused.is_some()
            || self
                .actions
                .iter()
                .any(|(_, o)| !matches!(o, ActionOutcome::Done))
    }
}

/// Final report: `removed` worktrees, `failed` items (refused or with a failed action).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    pub removed: usize,
    pub failed: usize,
    /// Started items, in plan order (whatever the completion order).
    pub details: Vec<ItemReport>,
    /// Items not started because [`Progress::stop`] returned `true`.
    pub not_run: usize,
}

impl Report {
    /// `DeleteBranch` actions that succeeded.
    #[must_use]
    pub fn branches_deleted(&self) -> usize {
        self.count_done(|a| matches!(a, Action::DeleteBranch { .. }))
    }

    /// `DeleteNeonBranch` actions that succeeded.
    #[must_use]
    pub fn neon_deleted(&self) -> usize {
        self.count_done(|a| matches!(a, Action::DeleteNeonBranch { .. }))
    }

    fn count_done(&self, pred: impl Fn(&Action) -> bool) -> usize {
        self.details
            .iter()
            .flat_map(|d| &d.actions)
            .filter(|(a, o)| pred(a) && *o == ActionOutcome::Done)
            .count()
    }
}

/// Re-reads the worktree of `item` and refuses when it is gone, its HEAD or
/// branch changed, or it carries a risk it did not have at selection time.
/// PR, Neon, current and default-branch facts come from the selection-time row.
///
/// # Errors
///
/// The refusal reason.
pub fn recheck(git: &Git<'_>, item: &PlanItem) -> Result<(), String> {
    let old = &item.row;
    let entries = git
        .worktrees()
        .map_err(|e| format!("cannot list worktrees: {e:#}"))?;
    let entry = entries
        .iter()
        .find(|e| e.path == old.path)
        .ok_or_else(|| "the worktree is no longer listed by git".to_owned())?;
    if entry.head != old.head {
        return Err(format!(
            "HEAD changed ({} → {})",
            old.head.as_deref().unwrap_or("none"),
            entry.head.as_deref().unwrap_or("none")
        ));
    }
    if entry.branch != old.branch {
        return Err(format!(
            "branch changed ({} → {})",
            old.branch.as_deref().unwrap_or("detached"),
            entry.branch.as_deref().unwrap_or("detached")
        ));
    }
    let facts = local_facts(git, entry).map_err(|e| format!("cannot read status: {e:#}"))?;
    let mut fresh = old.clone();
    fresh.is_primary = entry.is_primary;
    fresh.locked.clone_from(&entry.locked);
    fresh.prunable.clone_from(&entry.prunable);
    fresh.files = facts.files;
    let risks = fresh.compute_risks();
    if !risks.is_subset(&old.risks) {
        let new: Vec<_> = risks
            .iter()
            .filter(|r| !old.risks.contains(*r))
            .map(crate::model::risk::Risk::as_str)
            .collect();
        return Err(format!("new risk since selection: {}", new.join(", ")));
    }
    Ok(())
}

/// Receives the progress of [`execute_with`], always on the calling thread.
pub trait Progress {
    /// One event (events of an item are in order).
    fn event(&mut self, event: Event);
    /// Called about every 100 ms while parallel jobs run without news
    /// (redraw, poll for signals).
    fn idle(&mut self) {}
    /// Asked before each item starts: `true` starts no new item (the items
    /// in progress finish, worktree and follow-ups).
    fn stop(&mut self) -> bool {
        false
    }
}

/// [`Progress`] from two closures.
struct Callbacks<'a> {
    reporter: &'a mut dyn FnMut(Event),
    stop: &'a mut dyn FnMut() -> bool,
}

impl Progress for Callbacks<'_> {
    fn event(&mut self, event: Event) {
        (self.reporter)(event);
    }

    fn stop(&mut self) -> bool {
        (self.stop)()
    }
}

/// How [`execute_with`] runs.
#[derive(Clone, Copy)]
pub struct ExecOptions<'a> {
    /// Worktree removals running at once (`0` counts as 1). 1 runs every item
    /// to its end before the next one starts (the original sequential order).
    pub jobs: usize,
    /// Waits between Neon retries.
    pub sleep: &'a Sleeper<'a>,
}

impl Default for ExecOptions<'_> {
    fn default() -> Self {
        Self {
            jobs: 1,
            sleep: &std::thread::sleep,
        }
    }
}

/// What every action needs.
struct Ctx<'a> {
    /// Bound to the primary worktree, or why it could not be found.
    git: Result<Git<'a>, String>,
    neon: &'a Neon<'a>,
    project_id: Option<&'a str>,
    sleep: &'a Sleeper<'a>,
}

/// One item in progress: started, maybe refused, some actions run.
struct ItemRun {
    detail: ItemReport,
    /// Why the remaining actions are skipped.
    failure: Option<String>,
}

impl ItemRun {
    /// Reports the item started and re-checks it ([`recheck`]).
    fn begin(ctx: &Ctx<'_>, item: &PlanItem, emit: &mut dyn FnMut(Event)) -> Self {
        let id = item.row.id;
        emit(Event::ItemStarted {
            id,
            path: item.row.path.clone(),
        });
        let mut run = Self {
            detail: ItemReport {
                id,
                path: item.row.path.clone(),
                refused: None,
                actions: Vec::new(),
            },
            failure: None,
        };
        let checked = match &ctx.git {
            Ok(git) => recheck(git, item),
            Err(e) => Err(e.clone()),
        };
        if let Err(reason) = checked {
            emit(Event::Refused {
                id,
                reason: reason.clone(),
            });
            run.detail.refused = Some(reason.clone());
            run.failure = Some(reason);
        }
        run
    }

    /// The worktree removal ran and succeeded.
    fn removed(&self) -> bool {
        self.detail
            .actions
            .iter()
            .any(|(a, o)| matches!(a, Action::RemoveWorktree { .. }) && *o == ActionOutcome::Done)
    }

    /// Runs `actions`; after the first failure the others are skipped. A
    /// refused item runs and reports nothing.
    fn run(&mut self, ctx: &Ctx<'_>, actions: &[Action], emit: &mut dyn FnMut(Event)) {
        if self.detail.refused.is_some() {
            return;
        }
        let id = self.detail.id;
        for action in actions {
            if let Some(prev) = &self.failure {
                let reason = format!("not run: {prev}");
                emit(Event::ActionSkipped {
                    id,
                    action: action.clone(),
                    reason: reason.clone(),
                });
                self.detail
                    .actions
                    .push((action.clone(), ActionOutcome::Skipped(reason)));
                continue;
            }
            emit(Event::ActionStarted {
                id,
                action: action.clone(),
            });
            match run_action(ctx, id, action, emit) {
                Ok(()) => {
                    emit(Event::ActionDone {
                        id,
                        action: action.clone(),
                    });
                    self.detail
                        .actions
                        .push((action.clone(), ActionOutcome::Done));
                }
                Err(e) => {
                    let error = format!("{e:#}");
                    self.failure = Some(
                        match action {
                            Action::RemoveWorktree { .. } => "the worktree was not removed",
                            Action::DeleteBranch { .. } => "the branch was not deleted",
                            Action::DeleteNeonBranch { .. } => "the Neon branch was not deleted",
                        }
                        .to_owned(),
                    );
                    emit(Event::ActionFailed {
                        id,
                        action: action.clone(),
                        error: error.clone(),
                    });
                    self.detail
                        .actions
                        .push((action.clone(), ActionOutcome::Failed(error)));
                }
            }
        }
    }

    /// Reports the item finished.
    fn end(self, emit: &mut dyn FnMut(Event)) -> ItemReport {
        emit(Event::ItemFinished {
            id: self.detail.id,
            ok: !self.detail.failed(),
        });
        self.detail
    }
}

fn run_action(
    ctx: &Ctx<'_>,
    id: usize,
    action: &Action,
    emit: &mut dyn FnMut(Event),
) -> anyhow::Result<()> {
    let git = ctx.git.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?;
    match action {
        Action::RemoveWorktree { path, force } => git.worktree_remove(path, *force),
        Action::DeleteBranch { name, force } => git.branch_delete(name, *force),
        Action::DeleteNeonBranch { id: branch_id, .. } => match ctx.project_id {
            Some(project) => neon_retry::delete_neon_branch(
                ctx.neon,
                project,
                branch_id,
                ctx.sleep,
                &mut |retry| {
                    emit(Event::Retrying {
                        id,
                        action: action.clone(),
                        attempt: retry.attempt,
                        max: retry.max,
                        delay: retry.delay,
                        error: retry.error.clone(),
                    });
                },
            ),
            None => anyhow::bail!("NEON_PROJECT_ID not set in mise.toml"),
        },
    }
}

/// Runs `plan` item by item. Each item is re-checked first ([`recheck`]); a
/// refused item runs nothing. Within an item, the first failure skips the
/// remaining actions (a worktree that stays keeps its branch and Neon branch);
/// other items still run.
///
/// `git` may be bound to any worktree: every command runs from the primary
/// one ([`Git::at_primary`]), so removing the current worktree is safe.
pub fn execute(
    plan: &Plan,
    git: &Git<'_>,
    neon: &Neon<'_>,
    project_id: Option<&str>,
    reporter: &mut dyn FnMut(Event),
) -> Report {
    execute_until(plan, git, neon, project_id, reporter, &mut || false)
}

/// [`execute`], asking `stop` before each item: once it returns `true`, the
/// remaining items are not started and counted in [`Report::not_run`]. An item
/// already started always runs to its end (worktree, branch, Neon branch stay
/// consistent). Used for SIGINT/SIGTERM/SIGHUP and Ctrl-C while executing.
pub fn execute_until(
    plan: &Plan,
    git: &Git<'_>,
    neon: &Neon<'_>,
    project_id: Option<&str>,
    reporter: &mut dyn FnMut(Event),
    stop: &mut dyn FnMut() -> bool,
) -> Report {
    execute_with(
        plan,
        git,
        neon,
        project_id,
        ExecOptions::default(),
        &mut Callbacks { reporter, stop },
    )
}

/// Runs `plan` with `options`, reporting to `progress` (on this thread).
///
/// `jobs` 1: [`execute_until`]'s order, item after item. Above 1: up to
/// `jobs` worktree removals (re-check, then `git worktree remove`) run at
/// once; local branch and Neon deletions run one at a time, each as soon as
/// its worktree is removed, but a branch shared by several removed worktrees
/// waits for all of them. The current worktree is removed alone, after every
/// other item finished. Per-item rules are the same as [`execute`]'s, and
/// [`Report::details`] stays in plan order.
pub fn execute_with(
    plan: &Plan,
    git: &Git<'_>,
    neon: &Neon<'_>,
    project_id: Option<&str>,
    options: ExecOptions<'_>,
    progress: &mut dyn Progress,
) -> Report {
    let ctx = Ctx {
        git: git
            .at_primary()
            .map_err(|e| format!("cannot find the main checkout: {e:#}")),
        neon,
        project_id,
        sleep: options.sleep,
    };
    let (details, not_run) = if options.jobs <= 1 {
        sequential(plan, &ctx, progress)
    } else {
        parallel::run(plan, &ctx, options.jobs, progress)
    };
    let removed = details
        .iter()
        .flat_map(|d| &d.actions)
        .filter(|(a, o)| matches!(a, Action::RemoveWorktree { .. }) && *o == ActionOutcome::Done)
        .count();
    Report {
        removed,
        failed: details.iter().filter(|d| d.failed()).count(),
        details,
        not_run,
    }
}

/// Item after item; returns the reports and the number of items not run.
fn sequential(plan: &Plan, ctx: &Ctx<'_>, progress: &mut dyn Progress) -> (Vec<ItemReport>, usize) {
    let mut details = Vec::new();
    for (index, item) in plan.items.iter().enumerate() {
        if progress.stop() {
            return (details, plan.items.len() - index);
        }
        let mut emit = |event| progress.event(event);
        let mut run = ItemRun::begin(ctx, item, &mut emit);
        run.run(ctx, &item.actions, &mut emit);
        details.push(run.end(&mut emit));
    }
    (details, 0)
}
