//! `progenes worktree cleanup`: interactive TUI (default), `--dry-run`,
//! `--list` and `--json`.
//!
//! Interactive flow: TTY check → inventory → table (select, options) →
//! review of the plan → confirmation → execution with a status table (one
//! line per worktree; up to `--jobs` removals at once) → Done summary (any
//! key exits) → report printed on stdout in plan order.
//! `--dry-run` stops after the confirmation and prints the plan.

use anyhow::{Context as _, bail};

use super::CleanupArgs;
use super::screen::{WorktreeScreen, plan_text, report_lines, summary};
use super::status::StatusTable;
use crate::cmd::interactive::{
    BrowseEnd, Emit, LogUpdate, browse, finish_run, new_app, run_with_progress, theme_from_env,
};
use crate::cmd::{Context, Status};
use crate::execute::{Event, ExecOptions, Progress, execute_with};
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
pub fn run(args: &CleanupArgs, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    let opts = &args.output;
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
    interactive(inventory, opts.dry_run, args.jobs, theme_from_env(), ctx)
}

/// Feeds the status table from executor events and redraws it.
struct TableProgress<'a, 'e> {
    emit: &'a mut Emit<'e>,
    stop: &'a dyn Fn() -> bool,
    table: &'a mut StatusTable,
    title: &'a str,
}

impl TableProgress<'_, '_> {
    fn redraw(&mut self) {
        let update = LogUpdate::Replace {
            title: format!("{} · {}", self.title, self.table.header()),
            lines: self.table.lines(),
        };
        (self.emit)(update, None);
    }
}

impl Progress for TableProgress<'_, '_> {
    fn event(&mut self, event: Event) {
        self.table.apply(&event);
        self.redraw();
    }

    fn idle(&mut self) {
        (self.emit)(LogUpdate::Append(Vec::new()), None);
    }

    fn stop(&mut self) -> bool {
        (self.stop)()
    }
}

fn interactive(
    inventory: WorktreeInventory,
    dry_run: bool,
    jobs: usize,
    theme: Theme,
    ctx: &mut Context<'_>,
) -> anyhow::Result<Status> {
    let warnings = inventory.warnings.clone();
    let rows = inventory.rows.clone();
    let primary = inventory.primary.clone();
    let keymap = ctx.ui.keymap(ctx.runner, ctx.err);
    let mut app = new_app(
        WorktreeScreen::new(inventory, dry_run).with_jobs(jobs),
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
        ctx.out.write_all(plan_text(&plan, jobs).as_bytes())?;
        return Ok(Status::Success);
    }

    let git = Git::new(ctx.runner, &ctx.cwd);
    let neon = Neon::new(ctx.runner);
    let project = ctx.config.neon_project_id.as_deref();
    let n = plan.items.len();
    let title = format!("Removing {n} worktree{}", if n == 1 { "" } else { "s" });
    let mut table = StatusTable::new(&plan, &primary);
    let (report, interrupted) = run_with_progress(
        ui.as_mut(),
        &mut app,
        format!("{title}…"),
        "Interrupted: no new worktree starts; the ones in progress finish…",
        |emit, stop| {
            let mut progress = TableProgress {
                emit,
                stop,
                table: &mut table,
                title: &title,
            };
            progress.redraw();
            execute_with(
                &plan,
                &git,
                &neon,
                project,
                ExecOptions {
                    jobs,
                    sleep: &std::thread::sleep,
                },
                &mut progress,
            )
        },
    );
    table.finish(&report);
    app.replace_log(format!("{title} · {}", table.header()), table.lines());
    finish_run(
        ui,
        &mut app,
        &summary(&report),
        interrupted,
        report.failed > 0,
        Some(&report_lines(&plan, &report)),
        ctx.out,
    )
}
