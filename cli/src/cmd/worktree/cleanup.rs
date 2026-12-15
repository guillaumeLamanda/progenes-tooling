//! `progenes worktree cleanup`: interactive TUI (default), `--dry-run`,
//! `--list` and `--json`.
//!
//! Interactive flow: TTY check → inventory → table (select, options) →
//! review of the plan → confirmation → execution with a progress log → Done
//! summary (any key exits) → summary printed again on stdout.
//! `--dry-run` stops after the confirmation and prints the plan.

use anyhow::{Context as _, bail};

use super::screen::{WorktreeScreen, action_text, event_lines, plan_text, summary};
use crate::cmd::interactive::{
    BrowseEnd, browse, finish_run, new_app, run_with_progress, theme_from_env,
};
use crate::cmd::{Context, ListOrDryRun, Status};
use crate::execute::{Event, execute_until};
use crate::model::worktree::{WorktreeInventory, scan_worktrees};
use crate::output::{worktree_table, write_warnings};
use crate::sys::git::Git;
use crate::sys::neon::Neon;
use crate::tui::theme::Theme;

/// Runs `worktree cleanup`.
///
/// # Errors
///
/// When the inventory cannot be built (not in a repository), output fails,
/// or the interactive modes have no terminal.
pub fn run(opts: &ListOrDryRun, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    if opts.list || opts.json {
        let inventory = scan_worktrees(ctx.runner, &ctx.cwd, &ctx.config)?;
        if opts.json {
            serde_json::to_writer_pretty(&mut *ctx.out, &inventory).context("cannot write JSON")?;
            writeln!(ctx.out)?;
        } else {
            write_warnings(ctx.err, &inventory.warnings)?;
            ctx.out
                .write_all(worktree_table(&inventory.rows).as_bytes())?;
        }
        return Ok(Status::Success);
    }
    // Interactive and --dry-run both need a selection, hence a terminal:
    // checked before the (slow) inventory.
    ctx.ui.check()?;
    let inventory = scan_worktrees(ctx.runner, &ctx.cwd, &ctx.config)?;
    write_warnings(ctx.err, &inventory.warnings)?;
    if inventory.rows.iter().all(|row| row.is_primary) {
        writeln!(ctx.out, "No worktree to remove.")?;
        return Ok(Status::Success);
    }
    interactive(inventory, opts.dry_run, theme_from_env(), ctx)
}

fn interactive(
    inventory: WorktreeInventory,
    dry_run: bool,
    theme: Theme,
    ctx: &mut Context<'_>,
) -> anyhow::Result<Status> {
    let warnings = inventory.warnings.clone();
    let rows = inventory.rows.clone();
    let keymap = ctx.ui.keymap(ctx.runner, ctx.err);
    let mut app = new_app(
        WorktreeScreen::new(inventory, dry_run),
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
    let mut sorted: Vec<usize> = plan.items.iter().map(|item| item.row.id).collect();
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

    let git = Git::new(ctx.runner, &ctx.cwd);
    let neon = Neon::new(ctx.runner);
    let project = ctx.config.neon_project_id.as_deref();
    let n = plan.items.len();
    let (report, interrupted) = run_with_progress(
        ui.as_mut(),
        &mut app,
        format!("Removing {n} worktree{}…", if n == 1 { "" } else { "s" }),
        "Interrupted: stopping before the next worktree…",
        |emit, stop| {
            execute_until(
                &plan,
                &git,
                &neon,
                project,
                &mut |event: Event| {
                    let status = match &event {
                        Event::ActionStarted { action, .. } => {
                            Some(format!("Running: {}", action_text(action)))
                        }
                        _ => None,
                    };
                    emit(event_lines(&event), status);
                },
                &mut || stop(),
            )
        },
    );
    finish_run(
        ui,
        &mut app,
        &summary(&report),
        interrupted,
        report.failed > 0,
        ctx.out,
    )
}
