//! `progenes db cleanup`: interactive TUI (default), `--dry-run`, `--list`
//! and `--json`.
//!
//! Interactive flow: project check → TTY check → inventory (deletable
//! branches only) → table (select; `o` orphans, `A` archived) → review →
//! confirmation (`y`, or `delete in use`) → deletion by ID with a progress
//! log → Done summary → summary printed again on stdout. `--dry-run` stops
//! after the confirmation and prints the plan.

use anyhow::{Context as _, bail};

use super::plan::{NeonEvent, execute};
use super::screen::{DbScreen, event_lines, plan_text, summary};
use crate::cmd::interactive::{
    BrowseEnd, LogUpdate, browse, finish_run, new_app, run_with_progress, theme_from_env,
};
use crate::cmd::{Context, ListOrDryRun, Status};
use crate::model::neon_branch::{NeonInventory, scan_neon_branches};
use crate::output::{neon_table, write_warnings};
use crate::sys::neon::Neon;
use crate::tui::theme::Theme;

const EMPTY: &str = "No deletable branches found.";

/// Runs `db cleanup`.
///
/// # Errors
///
/// When `NEON_PROJECT_ID` is missing, Neon cannot list branches, output
/// fails, or the interactive modes have no terminal.
pub fn run(opts: &ListOrDryRun, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    if opts.list || opts.json {
        let inventory = scan_neon_branches(ctx.runner, &ctx.cwd, &ctx.config)?;
        if opts.json {
            serde_json::to_writer_pretty(&mut *ctx.out, &inventory).context("cannot write JSON")?;
            writeln!(ctx.out)?;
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
    let project = ctx.config.require_neon_project()?.to_owned();
    ctx.ui.check()?;
    let inventory = scan_neon_branches(ctx.runner, &ctx.cwd, &ctx.config)?;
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
