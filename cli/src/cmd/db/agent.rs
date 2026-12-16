//! `db cleanup --select/--orphans/--archived`: the TUI's selection, plan,
//! confirmation and execution without a terminal (agent mode,
//! `skills/progenes/references/cli-contract.md`).
//!
//! The selection is by Neon branch ID (never by name) plus the rows `o` and
//! `A` pick in the TUI; the plan and its confirmation are [`NeonPlan`]'s; the
//! deletion is [`execute`] (the Neon list is re-read before the first
//! deletion), with progress lines on stderr.

use std::collections::BTreeSet;

use serde::Serialize;

use super::CleanupArgs;
use super::plan::{
    NeonEvent, NeonPlan, execute, in_use, picked_by_archived, picked_by_orphans, row_warnings,
};
use super::screen::{event_lines, plan_text, summary};
use crate::cmd::agent::{
    StopOnSignal, check_confirmation, confirm_hint, confirmation_refused, run_status,
};
use crate::cmd::interactive::lines_text;
use crate::cmd::outcome::{Failure, KindExt as _, write_json};
use crate::cmd::{Context, Status};
use crate::model::neon_branch::{NeonBranchRow, NeonInventory, scan_neon_branches};
use crate::model::risk::Confirmation;
use crate::output::write_warnings;
use crate::sys::neon::Neon;

/// Runs `db cleanup` with `--select`, `--orphans` or `--archived`.
///
/// # Errors
///
/// A tagged [`Failure`]: `neon` (inventory), `invalid_selection` and
/// `confirmation_required` (exit code 2), `output`.
pub fn run(args: &CleanupArgs, project: &str, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    let json = args.output.json;
    let inventory = scan_neon_branches(ctx.runner, &ctx.cwd, &ctx.config).kind("neon")?;
    write_warnings(ctx.err, &inventory.warnings).kind("output")?;
    let plan = NeonPlan::new(select(&inventory, args)?);

    if args.output.dry_run {
        if json {
            write_json(ctx.out, &DryRunDoc::new(&plan, &inventory.warnings)).kind("output")?;
        } else if plan.rows.is_empty() {
            writeln!(ctx.out, "Dry run: no branch selected, nothing to delete.")?;
        } else {
            writeln!(ctx.out, "Dry run: nothing was changed. Planned actions:\n")?;
            ctx.out.write_all(plan_text(&plan).as_bytes())?;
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
            .rows
            .iter()
            .filter(|row| !row_warnings(row).is_empty())
            .map(|row| {
                format!(
                    "{} ({}): {}",
                    row.branch.name,
                    row.branch.id,
                    row_warnings(row).join("; ")
                )
            })
            .collect();
        let risks: Vec<RiskDoc> = plan.rows.iter().map(RiskDoc::new).collect();
        return Err(confirmation_refused(&reason, plan.confirmation, &lines, risks).into());
    }

    let mut outcomes: Vec<Outcome> = vec![Outcome::NotRun; plan.rows.len()];
    let mut report = super::plan::NeonReport::default();
    let mut interrupted = None;
    if !plan.rows.is_empty() {
        let signals = StopOnSignal::install();
        let neon = Neon::new(ctx.runner);
        let err = &mut *ctx.err;
        let position = |id: usize| plan.rows.iter().position(|row| row.id == id);
        report = execute(
            &plan,
            &neon,
            project,
            &std::thread::sleep,
            &mut |event| {
                let _ = err.write_all(lines_text(&event_lines(&event)).as_bytes());
                let (id, outcome) = match event {
                    NeonEvent::Deleted { id, .. } => (id, Outcome::Done),
                    NeonEvent::Refused { id, reason } => (id, Outcome::Refused(reason)),
                    NeonEvent::Failed { id, error, .. } => (id, Outcome::Failed(error)),
                    NeonEvent::Started { .. } | NeonEvent::Retrying { .. } => return,
                };
                if let Some(index) = position(id) {
                    outcomes[index] = outcome;
                }
            },
            &|| signals.stop(),
        );
        interrupted = signals.signal();
    }

    let summary = summary(&report);
    if json {
        write_json(
            ctx.out,
            &ReportDoc::new(&plan, &outcomes, &report, interrupted, &inventory.warnings),
        )
        .kind("output")?;
    } else if plan.rows.is_empty() {
        writeln!(ctx.out, "No branch selected, nothing to delete.")?;
    } else if interrupted.is_some() {
        writeln!(ctx.out, "Interrupted: {summary}")?;
    } else {
        writeln!(ctx.out, "{summary}")?;
    }
    Ok(run_status(interrupted, report.failed > 0))
}

/// The rows to delete, in inventory order: those whose ID is in `--select`,
/// plus the orphans (`--orphans`) and the archived branches (`--archived`).
///
/// # Errors
///
/// `invalid_selection` (exit code 2) when an ID is not a deletable branch
/// of the inventory. Nothing runs.
pub fn select(inv: &NeonInventory, args: &CleanupArgs) -> Result<Vec<NeonBranchRow>, Failure> {
    let unknown: Vec<&str> = args
        .select
        .iter()
        .filter(|id| inv.rows.iter().all(|row| row.branch.id != **id))
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        return Err(Failure::usage(
            "invalid_selection",
            format!(
                "no deletable Neon branch with ID {}; nothing was changed (--select takes IDs, \
                 not names, see --list; default, protected and main branches are never deleted)",
                unknown.join(", ")
            ),
        )
        .with("unknown_ids", &unknown));
    }
    let ids: BTreeSet<&str> = args.select.iter().map(String::as_str).collect();
    Ok(inv
        .rows
        .iter()
        .filter(|row| {
            ids.contains(row.branch.id.as_str())
                || (args.orphans && picked_by_orphans(row))
                || (args.archived && picked_by_archived(row))
        })
        .cloned()
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    NotRun,
    Done,
    Refused(String),
    Failed(String),
}

// ---- JSON documents ----------------------------------------------------------

/// `neon branches delete <id>`, the only action of a branch.
#[derive(Debug, Serialize)]
struct DeleteAction<'a> {
    kind: &'static str,
    id: &'a str,
    name: &'a str,
}

impl<'a> DeleteAction<'a> {
    fn new(row: &'a NeonBranchRow) -> Self {
        Self {
            kind: "delete_neon_branch",
            id: &row.branch.id,
            name: &row.branch.name,
        }
    }
}

/// One branch of the dry-run plan; `id` is the Neon branch ID.
#[derive(Debug, Serialize)]
struct PlannedItem<'a> {
    id: &'a str,
    name: &'a str,
    state: &'a str,
    orphan: bool,
    archived: bool,
    in_use: bool,
    git_branch: Option<&'a str>,
    worktree: Option<String>,
    /// Why deleting it needs care (empty for an orphan).
    warnings: Vec<String>,
    actions: [DeleteAction<'a>; 1],
}

impl<'a> PlannedItem<'a> {
    fn new(row: &'a NeonBranchRow) -> Self {
        Self {
            id: &row.branch.id,
            name: &row.branch.name,
            state: &row.branch.state,
            orphan: row.orphan,
            archived: row.branch.is_archived(),
            in_use: in_use(row),
            git_branch: row.git_branch.as_deref(),
            worktree: row
                .worktree
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            warnings: row_warnings(row),
            actions: [DeleteAction::new(row)],
        }
    }
}

/// `{"dry_run": true, "items", "confirmation", "warnings"}`.
#[derive(Debug, Serialize)]
struct DryRunDoc<'a> {
    dry_run: bool,
    items: Vec<PlannedItem<'a>>,
    confirmation: Confirmation,
    warnings: &'a [String],
}

impl<'a> DryRunDoc<'a> {
    fn new(plan: &'a NeonPlan, warnings: &'a [String]) -> Self {
        Self {
            dry_run: true,
            items: plan.rows.iter().map(PlannedItem::new).collect(),
            confirmation: plan.confirmation,
            warnings,
        }
    }
}

/// Why one branch needs the phrase, in the `confirmation_required` refusal.
#[derive(Debug, Serialize)]
struct RiskDoc {
    id: String,
    name: String,
    in_use: bool,
    risks: Vec<String>,
}

impl RiskDoc {
    fn new(row: &NeonBranchRow) -> Self {
        Self {
            id: row.branch.id.clone(),
            name: row.branch.name.clone(),
            in_use: in_use(row),
            risks: row_warnings(row),
        }
    }
}

#[derive(Debug, Serialize)]
struct ActionResult<'a> {
    #[serde(flatten)]
    action: DeleteAction<'a>,
    outcome: &'static str,
}

#[derive(Debug, Serialize)]
struct ItemResult<'a> {
    id: &'a str,
    name: &'a str,
    /// `done`, `failed`, `refused` (re-read of the Neon list) or `not_run`.
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    actions: [ActionResult<'a>; 1],
}

#[derive(Debug, Serialize)]
struct SummaryDoc {
    deleted: usize,
    failed: usize,
    not_run: usize,
    interrupted: Option<i32>,
}

/// `{"summary", "items", "warnings"}`, items in inventory order.
#[derive(Debug, Serialize)]
struct ReportDoc<'a> {
    summary: SummaryDoc,
    items: Vec<ItemResult<'a>>,
    warnings: &'a [String],
}

impl<'a> ReportDoc<'a> {
    fn new(
        plan: &'a NeonPlan,
        outcomes: &'a [Outcome],
        report: &super::plan::NeonReport,
        interrupted: Option<i32>,
        warnings: &'a [String],
    ) -> Self {
        let items = plan
            .rows
            .iter()
            .zip(outcomes)
            .map(|(row, outcome)| {
                let (status, reason) = match outcome {
                    Outcome::NotRun => ("not_run", None),
                    Outcome::Done => ("done", None),
                    Outcome::Refused(reason) => ("refused", Some(reason.as_str())),
                    Outcome::Failed(error) => ("failed", Some(error.as_str())),
                };
                let action_outcome = match outcome {
                    Outcome::Refused(_) => "not_run",
                    _ => status,
                };
                ItemResult {
                    id: &row.branch.id,
                    name: &row.branch.name,
                    status,
                    reason,
                    actions: [ActionResult {
                        action: DeleteAction::new(row),
                        outcome: action_outcome,
                    }],
                }
            })
            .collect();
        Self {
            summary: SummaryDoc {
                deleted: report.deleted,
                failed: report.failed,
                not_run: report.not_run,
                interrupted,
            },
            items,
            warnings,
        }
    }
}
