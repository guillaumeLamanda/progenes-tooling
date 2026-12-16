//! `progenes db cleanup`: interactive TUI (default), `--dry-run`, `--list`
//! and `--json`; `--select`, `--orphans` and `--archived` run without a
//! terminal ([`super::agent`]).
//!
//! Interactive flow: project check → TTY check → inventory (deletable
//! branches only) → table (select; `o` orphans, `A` archived) → review →
//! confirmation (`y`, or `delete in use`) → deletion by ID with a progress
//! log → Done summary → summary printed again on stdout. `--dry-run` stops
//! after the confirmation and prints the plan.

use anyhow::{Context as _, bail};

use super::CleanupArgs;
use super::plan::{NeonEvent, execute};
use super::screen::{DbScreen, event_lines, plan_text, summary};
use crate::cmd::agent::{dry_run_json_needs_selection, no_tty};
use crate::cmd::interactive::{
    BrowseEnd, LogUpdate, browse, finish_run, new_app, run_with_progress, theme_from_env,
};
use crate::cmd::outcome::{KindExt as _, write_json};
use crate::cmd::{Context, Status};
use crate::model::neon_branch::{NeonInventory, scan_neon_branches};
use crate::output::{neon_table, write_warnings};
use crate::sys::neon::Neon;
use crate::tui::theme::Theme;

const EMPTY: &str = "No deletable branches found.";

/// Long help: examples, the agent workflow, exit codes.
pub const HELP: &str = "\
Examples:
  progenes db cleanup                                # TUI: o orphans, A archived, Enter review
  progenes db cleanup --list                         # deletable branches as a table
  progenes db cleanup --json                         # inventory as JSON (rows with orphan, pr, worktree)
  progenes db cleanup --dry-run                      # TUI, prints the plan instead of running it

Without a terminal (agents, scripts), select by Neon branch ID, orphans or archived branches:
  progenes db cleanup --orphans --archived --dry-run --json
      # plan: {\"dry_run\": true, \"items\": [...], \"confirmation\": {\"kind\": \"yes\"}}
  progenes db cleanup --orphans --archived --yes --json
      # runs it: {\"summary\": {...}, \"items\": [{\"id\": \"br-...\", \"status\": \"done\", ...}]}
  progenes db cleanup --select br-cool-tree-123456 --confirm \"delete in use\"

--select takes IDs only (see --list), never names; default, protected and main branches are never
offered. Confirmation is the TUI's: --yes when every branch is an orphan, or archived without a
local branch, worktree or open PR; otherwise --confirm \"delete in use\" (--yes alone is refused).
The Neon branch list is read again before the first deletion: a branch whose ID is gone, or that
became default or protected, is refused.

With --json, stdout holds exactly one JSON document, errors included:
{\"error\": {\"kind\": \"...\", \"message\": \"...\"}}; progress goes to stderr.
Exit codes: 0 success, 1 error or a failed deletion, 2 invalid usage, unknown ID, missing or wrong
confirmation (kind confirmation_required, with confirmation and risks), interactive mode without
a terminal; 130/143 interrupted. See skills/progenes/references/cli-contract.md.";

/// Runs `db cleanup`.
///
/// # Errors
///
/// When `NEON_PROJECT_ID` is missing, Neon cannot list branches, output
/// fails, or the interactive modes have no terminal.
pub fn run(args: &CleanupArgs, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    let opts = &args.output;
    let selected = !args.select.is_empty() || args.orphans || args.archived;
    if opts.json && opts.dry_run && !selected {
        return Err(
            dry_run_json_needs_selection("--select <NEON_ID>..., --orphans or --archived").into(),
        );
    }
    if opts.list || (opts.json && !selected) {
        ctx.config.require_neon_project().kind("config")?;
        let inventory = scan_neon_branches(ctx.runner, &ctx.cwd, &ctx.config).kind("neon")?;
        if opts.json {
            write_json(ctx.out, &inventory).kind("output")?;
        } else {
            write_warnings(ctx.err, &inventory.warnings)?;
            if inventory.rows.is_empty() {
                writeln!(ctx.out, "{EMPTY}")?;
            } else {
                ctx.out.write_all(neon_table(&inventory.rows).as_bytes())?;
            }
        }
        return Ok(Status::Success);
    }
    // Cheap checks first, before the (slow) inventory.
    let project = ctx.config.require_neon_project().kind("config")?.to_owned();
    if selected {
        return super::agent::run(args, &project, ctx);
    }
    ctx.ui.check().map_err(no_tty)?;
    let inventory = scan_neon_branches(ctx.runner, &ctx.cwd, &ctx.config).kind("neon")?;
    write_warnings(ctx.err, &inventory.warnings)?;
    if inventory.rows.is_empty() {
        writeln!(ctx.out, "{EMPTY}")?;
        return Ok(Status::Success);
    }
    interactive(inventory, &project, opts.dry_run, theme_from_env(), ctx)
}

fn interactive(
    inventory: NeonInventory,
    project: &str,
    dry_run: bool,
    theme: Theme,
    ctx: &mut Context<'_>,
) -> anyhow::Result<Status> {
    let warnings = inventory.warnings.clone();
    let rows = inventory.rows.clone();
    let keymap = ctx.ui.keymap(ctx.runner, ctx.err);
    let mut app = new_app(
        DbScreen::new(inventory, project, dry_run),
        rows,
        theme,
        keymap,
        &warnings,
    );
    let mut ui = ctx.ui.open()?;

    let ids = match browse(ui.as_mut(), &mut app)? {
        BrowseEnd::Quit => return Ok(Status::Success),
        BrowseEnd::Interrupted(signal) => return Ok(Status::Interrupted(signal)),
        BrowseEnd::Confirmed(ids) => ids,
    };
    let plan = app
        .screen
        .take_plan()
        .context("internal error: confirmed without a reviewed plan")?;
    let mut sorted: Vec<usize> = plan.rows.iter().map(|row| row.id).collect();
    sorted.sort_unstable();
    if sorted != ids {
        bail!(
            "internal error: the reviewed plan does not match the selection; nothing was changed"
        );
    }

    if dry_run {
        drop(ui);
        writeln!(ctx.out, "Dry run: nothing was changed. Planned actions:\n")?;
        ctx.out.write_all(plan_text(&plan).as_bytes())?;
        return Ok(Status::Success);
    }

    let neon = Neon::new(ctx.runner);
    let n = plan.rows.len();
    let (report, interrupted) = run_with_progress(
        ui.as_mut(),
        &mut app,
        format!(
            "Deleting {n} Neon branch{}…",
            if n == 1 { "" } else { "es" }
        ),
        "Interrupted: stopping before the next branch…",
        |emit, stop| {
            execute(
                &plan,
                &neon,
                project,
                &std::thread::sleep,
                &mut |event| {
                    let status = match &event {
                        NeonEvent::Started { branch_id, .. } => {
                            Some(format!("Running: neon branches delete {branch_id}"))
                        }
                        NeonEvent::Retrying {
                            branch_id,
                            attempt,
                            max,
                            ..
                        } => Some(format!(
                            "Neon project locked: retrying neon branches delete {branch_id} ({attempt}/{max})"
                        )),
                        _ => None,
                    };
                    emit(LogUpdate::Append(event_lines(&event)), status);
                },
                stop,
            )
        },
    );
    finish_run(
        ui,
        &mut app,
        &summary(&report),
        interrupted,
        report.failed > 0,
        None,
        ctx.out,
    )
}
