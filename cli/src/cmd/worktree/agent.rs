//! `worktree cleanup --select …`: the TUI's selection, plan, confirmation
//! and execution without a terminal (agent mode, `skills/progenes/references/cli-contract.md`).
//!
//! The selection names worktrees by path or branch; the plan is
//! [`build_plan`]'s, with the options of `--keep-branch` / `--keep-neon` for
//! every selected worktree; the confirmation is the plan's (the TUI's), given
//! as `--yes` or `--confirm "<phrase>"`; execution is [`execute_with`] (same
//! re-checks) with progress lines on stderr.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use super::CleanupArgs;
use super::screen::{event_lines, plan_text, report_lines, summary};
use crate::cmd::agent::{
    StopOnSignal, check_confirmation, confirm_hint, confirmation_refused, run_status,
};
use crate::cmd::interactive::lines_text;
use crate::cmd::outcome::{Failure, KindExt as _, write_json};
use crate::cmd::{Context, Status};
use crate::execute::{ActionOutcome, Event, ExecOptions, Progress, Report, execute_with};
use crate::model::risk::{Confirmation, RiskSet};
use crate::model::worktree::{WorktreeInventory, scan_worktrees};
use crate::output::write_warnings;
use crate::plan::{Action, Plan, PlanItem, RowOptions, Selection, SkipTarget, build_plan};
use crate::sys::git::Git;
use crate::sys::neon::Neon;

/// Runs `worktree cleanup` with a non-empty `--select`.
///
/// # Errors
///
/// A tagged [`Failure`]: `git` (inventory), `invalid_selection` and
/// `confirmation_required` (exit code 2), `output`.
pub fn run(args: &CleanupArgs, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    let json = args.output.json;
    let inventory = scan_worktrees(ctx.runner, &ctx.cwd, &ctx.config).kind("git")?;
    write_warnings(ctx.err, &inventory.warnings).kind("output")?;
    let ids = resolve(&inventory, &args.select, &ctx.cwd)?;
    let options = RowOptions {
        delete_branch: !args.keep_branch,
        delete_neon: !args.keep_neon,
    };
    let selection: Vec<Selection> = ids
        .into_iter()
        .map(|id| Selection { id, options })
        .collect();
    let plan = build_plan(&inventory, &selection);

    if args.output.dry_run {
        if json {
            write_json(ctx.out, &DryRunDoc::new(&plan, &inventory.warnings)).kind("output")?;
        } else {
            writeln!(ctx.out, "Dry run: nothing was changed. Planned actions:\n")?;
            ctx.out.write_all(plan_text(&plan, args.jobs).as_bytes())?;
            writeln!(
                ctx.out,
                "\nConfirm with: {}",
                confirm_hint(plan.confirmation)
            )?;
        }
        return Ok(Status::Success);
    }

    if let Err(reason) = check_confirmation(plan.confirmation, &args.confirmation) {
        let lines: Vec<String> = plan
            .items
            .iter()
            .map(|item| format!("{}: {}", item_label(item), item.row.risks.label()))
            .collect();
        let risks: Vec<RiskDoc> = plan.items.iter().map(RiskDoc::new).collect();
        return Err(confirmation_refused(&reason, plan.confirmation, &lines, risks).into());
    }

    let signals = StopOnSignal::install();
    let runner = ctx.runner;
    let git = Git::new(runner, &ctx.cwd);
    let neon = Neon::new(runner);
    let mut progress = LineProgress {
        err: &mut *ctx.err,
        signals: &signals,
    };
    let report = execute_with(
        &plan,
        &git,
        &neon,
        ctx.config.neon_project_id.as_deref(),
        ExecOptions {
            jobs: args.jobs,
            sleep: &std::thread::sleep,
        },
        &mut progress,
    );
    let interrupted = signals.signal();
    drop(signals);

    let summary = summary(&report);
    if json {
        write_json(
            ctx.out,
            &ReportDoc::new(&plan, &report, interrupted, &inventory.warnings),
        )
        .kind("output")?;
    } else {
        ctx.out
            .write_all(lines_text(&report_lines(&plan, &report)).as_bytes())?;
        if interrupted.is_some() {
            writeln!(ctx.out, "\nInterrupted: {summary}")?;
        } else {
            writeln!(ctx.out, "\n{summary}")?;
        }
    }
    Ok(run_status(interrupted, report.failed > 0))
}

/// Executor events as text lines on stderr; stops on a signal.
struct LineProgress<'a> {
    err: &'a mut dyn std::io::Write,
    signals: &'a StopOnSignal,
}

impl Progress for LineProgress<'_> {
    fn event(&mut self, event: Event) {
        let _ = self
            .err
            .write_all(lines_text(&event_lines(&event)).as_bytes());
    }

    fn stop(&mut self) -> bool {
        self.signals.stop()
    }
}

fn item_label(item: &PlanItem) -> String {
    let path = item.row.path.to_string_lossy();
    match &item.row.branch {
        Some(branch) => format!("{branch} ({path})"),
        None => format!("detached ({path})"),
    }
}

// ---- selection -------------------------------------------------------------

/// Row ids named by `args`: each is a worktree path (absolute or relative to
/// `cwd`, compared after canonicalization; a missing directory still matches
/// its prunable worktree) or an exact branch name. Duplicates count once.
///
/// # Errors
///
/// `invalid_selection` (exit code 2), listing every argument that matches
/// no worktree, several worktrees, or the main checkout. Nothing runs.
pub fn resolve(
    inv: &WorktreeInventory,
    args: &[String],
    cwd: &Path,
) -> Result<Vec<usize>, Failure> {
    let keys: Vec<PathBuf> = inv.rows.iter().map(|row| canonical(&row.path)).collect();
    let mut ids = BTreeSet::new();
    let mut errors = Vec::new();
    for arg in args {
        let path = canonical(&cwd.join(arg));
        let matches: Vec<usize> = inv
            .rows
            .iter()
            .zip(&keys)
            .filter(|(row, key)| **key == path || row.branch.as_deref() == Some(arg.as_str()))
            .map(|(row, _)| row.id)
            .collect();
        let error = match matches.as_slice() {
            [] => Some(format!(
                "{arg}: no worktree has this path or branch (see --list)"
            )),
            [id] if inv.rows[*id].is_primary => {
                Some(format!("{arg}: the main checkout cannot be removed"))
            }
            [id] => {
                ids.insert(*id);
                None
            }
            many => Some(format!(
                "{arg}: ambiguous, matches {}",
                many.iter()
                    .map(|id| inv.rows[*id].path.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        };
        if let Some(error) = error {
            errors.push(SelectionError {
                arg: arg.clone(),
                error,
            });
        }
    }
    if errors.is_empty() {
        return Ok(ids.into_iter().collect());
    }
    let message = format!(
        "invalid --select, nothing was changed:\n  {}",
        errors
            .iter()
            .map(|e| e.error.as_str())
            .collect::<Vec<_>>()
            .join("\n  ")
    );
    Err(Failure::usage("invalid_selection", message).with("selection", errors))
}

#[derive(Debug, Serialize)]
struct SelectionError {
    arg: String,
    error: String,
}

/// `path` canonicalized; when it does not exist, its longest existing
/// ancestor canonicalized followed by the rest, after resolving `.` and `..`
/// lexically (a prunable worktree's directory is gone).
fn canonical(path: &Path) -> PathBuf {
    if let Ok(path) = path.canonicalize() {
        return path;
    }
    let mut lexical = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                lexical.pop();
            }
            other => lexical.push(other),
        }
    }
    let mut rest = Vec::new();
    let mut base = lexical.as_path();
    loop {
        if let Ok(found) = base.canonicalize() {
            return rest.iter().rev().fold(found, |acc, name| acc.join(name));
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                base = parent;
            }
            _ => return lexical,
        }
    }
}

// ---- JSON documents ----------------------------------------------------------

/// Something the plan keeps although the options asked to delete it.
#[derive(Debug, Serialize)]
struct KeptDoc<'a> {
    target: SkipTarget,
    reason: &'a str,
}

fn kept(plan: &Plan, id: usize) -> Vec<KeptDoc<'_>> {
    plan.skipped
        .iter()
        .filter(|s| s.id == id)
        .map(|s| KeptDoc {
            target: s.target,
            reason: &s.reason,
        })
        .collect()
}

/// One item of the dry-run plan.
#[derive(Debug, Serialize)]
struct PlannedItem<'a> {
    id: usize,
    path: String,
    branch: Option<&'a str>,
    risks: &'a RiskSet,
    options: RowOptions,
    actions: &'a [Action],
    kept: Vec<KeptDoc<'a>>,
}

/// `{"dry_run": true, "items", "risks", "confirmation", "warnings"}`.
#[derive(Debug, Serialize)]
struct DryRunDoc<'a> {
    dry_run: bool,
    items: Vec<PlannedItem<'a>>,
    /// Union of the items' risks.
    risks: &'a RiskSet,
    confirmation: Confirmation,
    warnings: &'a [String],
}

impl<'a> DryRunDoc<'a> {
    fn new(plan: &'a Plan, warnings: &'a [String]) -> Self {
        Self {
            dry_run: true,
            items: plan
                .items
                .iter()
                .map(|item| PlannedItem {
                    id: item.row.id,
                    path: item.row.path.to_string_lossy().into_owned(),
                    branch: item.row.branch.as_deref(),
                    risks: &item.row.risks,
                    options: item.options,
                    actions: &item.actions,
                    kept: kept(plan, item.row.id),
                })
                .collect(),
            risks: &plan.risks,
            confirmation: plan.confirmation,
            warnings,
        }
    }
}

/// The risks of one item, in the `confirmation_required` refusal.
#[derive(Debug, Serialize)]
struct RiskDoc {
    id: usize,
    path: String,
    branch: Option<String>,
    risks: RiskSet,
}

impl RiskDoc {
    fn new(item: &PlanItem) -> Self {
        Self {
            id: item.row.id,
            path: item.row.path.to_string_lossy().into_owned(),
            branch: item.row.branch.clone(),
            risks: item.row.risks.clone(),
        }
    }
}

/// One action of the report and its outcome.
#[derive(Debug, Serialize)]
struct ActionResult<'a> {
    #[serde(flatten)]
    action: &'a Action,
    /// `done`, `failed`, `skipped` (an earlier action of the item failed) or
    /// `not_run`.
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'a str>,
}

/// One item of the report.
#[derive(Debug, Serialize)]
struct ItemResult<'a> {
    id: usize,
    path: String,
    branch: Option<&'a str>,
    /// `done`, `failed`, `refused` (re-check) or `not_run` (interrupted).
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    actions: Vec<ActionResult<'a>>,
    kept: Vec<KeptDoc<'a>>,
}

#[derive(Debug, Serialize)]
struct SummaryDoc {
    removed: usize,
    failed: usize,
    not_run: usize,
    branches_deleted: usize,
    neon_deleted: usize,
    /// Signal number when interrupted.
    interrupted: Option<i32>,
}

/// `{"summary", "items", "warnings"}`, items in plan order.
#[derive(Debug, Serialize)]
struct ReportDoc<'a> {
    summary: SummaryDoc,
    items: Vec<ItemResult<'a>>,
    warnings: &'a [String],
}

impl<'a> ReportDoc<'a> {
    fn new(
        plan: &'a Plan,
        report: &'a Report,
        interrupted: Option<i32>,
        warnings: &'a [String],
    ) -> Self {
        let items = plan
            .items
            .iter()
            .map(|item| {
                let id = item.row.id;
                let base = ItemResult {
                    id,
                    path: item.row.path.to_string_lossy().into_owned(),
                    branch: item.row.branch.as_deref(),
                    status: "not_run",
                    reason: None,
                    actions: Vec::new(),
                    kept: kept(plan, id),
                };
                let Some(detail) = report.details.iter().find(|d| d.id == id) else {
                    let actions = item
                        .actions
                        .iter()
                        .map(|action| ActionResult {
                            action,
                            outcome: "not_run",
                            message: None,
                        })
                        .collect();
                    return ItemResult { actions, ..base };
                };
                let actions: Vec<ActionResult<'a>> = detail
                    .actions
                    .iter()
                    .map(|(action, outcome)| {
                        let (outcome, message) = match outcome {
                            ActionOutcome::Done => ("done", None),
                            ActionOutcome::Failed(error) => ("failed", Some(error.as_str())),
                            ActionOutcome::Skipped(reason) => ("skipped", Some(reason.as_str())),
                        };
                        ActionResult {
                            action,
                            outcome,
                            message,
                        }
                    })
                    .collect();
                let failure = actions
                    .iter()
                    .find(|a| a.outcome == "failed")
                    .and_then(|a| a.message);
                let (status, reason) = match (&detail.refused, failure) {
                    (Some(reason), _) => ("refused", Some(reason.as_str())),
                    (None, Some(error)) => ("failed", Some(error)),
                    (None, None) if detail.failed() => ("failed", None),
                    (None, None) => ("done", None),
                };
                ItemResult {
                    status,
                    reason,
                    actions,
                    ..base
                }
            })
            .collect();
        Self {
            summary: SummaryDoc {
                removed: report.removed,
                failed: report.failed,
                not_run: report.not_run,
                branches_deleted: report.branches_deleted(),
                neon_deleted: report.neon_deleted(),
                interrupted,
            },
            items,
            warnings,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_resolves_missing_tails_from_an_existing_ancestor() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("repo")).unwrap();
        assert_eq!(canonical(&root.join("repo/./")), root.join("repo"));
        assert_eq!(canonical(&root.join("repo/../gone")), root.join("gone"));
        assert_eq!(canonical(&root.join("a/b/../c")), root.join("a/c"));
    }
}
