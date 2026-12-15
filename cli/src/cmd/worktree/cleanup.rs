//! `progenes worktree cleanup`: interactive TUI (default), `--dry-run`,
//! `--list` and `--json`.
//!
//! Interactive flow: TTY check → inventory → table (select, options) →
//! review of the plan → confirmation → execution with a progress log → Done
//! summary (any key exits) → summary printed again on stdout.
//! `--dry-run` stops after the confirmation and prints the plan.

use std::cell::Cell;

use anyhow::{Context as _, bail};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

use super::screen::{WorktreeScreen, action_text, event_lines, lines_text, plan_text, summary};
use crate::cmd::interactive::{BrowseEnd, Ui, browse, wait_done};
use crate::cmd::{Context, ListOrDryRun, Status};
use crate::execute::{Event, Report, execute_until};
use crate::model::worktree::{WorktreeInventory, scan_worktrees};
use crate::output::{worktree_table, write_warnings};
use crate::plan::Plan;
use crate::sys::git::Git;
use crate::sys::neon::Neon;
use crate::tui::app::App;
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
    let color = !Theme::no_color_requested(std::env::var_os("NO_COLOR").as_deref());
    interactive(inventory, opts.dry_run, Theme::new(color), ctx)
}

fn interactive(
    inventory: WorktreeInventory,
    dry_run: bool,
    theme: Theme,
    ctx: &mut Context<'_>,
) -> anyhow::Result<Status> {
    let warnings = inventory.warnings.join(" · ");
    let rows = inventory.rows.clone();
    let keymap = ctx.ui.keymap(ctx.runner, ctx.err);
    let mut app =
        App::new(WorktreeScreen::new(inventory, dry_run), rows, theme).with_keymap(keymap);
    if !warnings.is_empty() {
        app.set_status(warnings);
    }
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

    let (report, interrupted) = run_plan(
        &plan,
        ui.as_mut(),
        &mut app,
        &Git::new(ctx.runner, &ctx.cwd),
        &Neon::new(ctx.runner),
        ctx.config.neon_project_id.as_deref(),
    );
    let text = summary(&report);
    let signal = if let Some(signal) = interrupted {
        Some(signal)
    } else {
        app.push_log(Line::raw(""));
        app.push_log(Line::styled(
            text.clone(),
            Style::new().add_modifier(Modifier::BOLD),
        ));
        app.finish(text.clone());
        // Things were deleted: a terminal error must not hide the report.
        wait_done(ui.as_mut(), &mut app).ok().flatten()
    };
    drop(ui);

    // Again on the normal screen, so it stays in the scrollback.
    ctx.out.write_all(lines_text(app.log()).as_bytes())?;
    if interrupted.is_some() {
        writeln!(ctx.out, "\nInterrupted: {text}")?;
    } else {
        writeln!(ctx.out)?;
    }
    Ok(match signal {
        Some(signal) => Status::Interrupted(signal),
        None if report.failed > 0 => Status::Failed,
        None => Status::Success,
    })
}

/// Executes `plan` inside the TUI, logging progress and redrawing after each
/// event. Interruptions (signal, Ctrl-C) are polled after each event and
/// before the first item: the item in progress finishes, the next ones are
/// not started.
fn run_plan(
    plan: &Plan,
    ui: &mut dyn Ui,
    app: &mut App<WorktreeScreen>,
    git: &Git<'_>,
    neon: &Neon<'_>,
    project: Option<&str>,
) -> (Report, Option<i32>) {
    let n = plan.items.len();
    app.start_running(format!(
        "Removing {n} worktree{}…",
        if n == 1 { "" } else { "s" }
    ));
    let interrupt = Cell::new(None);
    let poll = |ui: &mut dyn Ui, app: &mut App<WorktreeScreen>| {
        if interrupt.get().is_none()
            && let Ok(Some(signal)) = ui.poll_interrupt()
        {
            interrupt.set(Some(signal));
            app.push_log(Line::styled(
                "Interrupted: stopping before the next worktree…",
                Style::new().add_modifier(Modifier::BOLD),
            ));
        }
    };
    // Draw failures are ignored while executing: the run must not stop
    // half-way because the terminal went away (SIGHUP stops it cleanly).
    let _ = ui.draw(&mut |frame| app.render(frame));
    poll(ui, app);

    let report = execute_until(
        plan,
        git,
        neon,
        project,
        &mut |event: Event| {
            if let Event::ActionStarted { action, .. } = &event {
                app.set_status(format!("Running: {}", action_text(action)));
            }
            for line in event_lines(&event) {
                app.push_log(line);
            }
            let _ = ui.draw(&mut |frame| app.render(frame));
            poll(ui, app);
        },
        &mut || interrupt.get().is_some(),
    );
    app.set_status("");
    (report, interrupt.get())
}
