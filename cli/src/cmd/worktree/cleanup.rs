//! `progenes worktree cleanup`: interactive TUI (default), `--dry-run`,
//! `--list` and `--json`; `--select …` runs without a terminal
//! ([`super::agent`]).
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
use crate::cmd::agent::{dry_run_json_needs_selection, no_tty};
use crate::cmd::interactive::{
    BrowseEnd, Emit, LogUpdate, browse, finish_run, new_app, run_with_progress, theme_from_env,
};
use crate::cmd::outcome::{KindExt as _, write_json};
use crate::cmd::{Context, Status};
use crate::execute::{Event, ExecOptions, Progress, execute_with};
use crate::model::worktree::{WorktreeInventory, scan_worktrees};
use crate::output::{worktree_table, write_warnings};
use crate::sys::git::Git;
use crate::sys::neon::Neon;
use crate::tui::theme::Theme;

/// Long help: examples, the agent workflow, exit codes.
pub const HELP: &str = "\
Examples:
  progenes worktree cleanup                          # TUI: select, review, confirm
  progenes worktree cleanup --list                   # inventory as a table
  progenes worktree cleanup --json                   # inventory as JSON (rows with their risks)
  progenes worktree cleanup --dry-run                # TUI, prints the plan instead of running it

Without a terminal (agents, scripts), select worktrees by path or branch:
  progenes worktree cleanup --select feat/x --dry-run --json
      # plan: {\"dry_run\": true, \"items\": [...], \"confirmation\": {\"kind\": \"phrase\", \"phrase\": \"remove unmerged\"}}
  progenes worktree cleanup --select feat/x --confirm \"remove unmerged\" --json
      # runs it: {\"summary\": {...}, \"items\": [{\"id\", \"status\": \"done\", \"actions\": [...]}]}
  progenes worktree cleanup --select ../old-wt --keep-branch --keep-neon --yes

Confirmation is the TUI's: --yes when every worktree is safe or prunable, else --confirm with the
phrase of the most severe risk (remove unmerged, remove default, discard changes, remove locked,
remove current). --yes alone on such a plan is refused. Before each removal the worktree is
re-scanned; it is refused if its HEAD, branch or risks changed since the selection.

With --json, stdout holds exactly one JSON document, errors included:
{\"error\": {\"kind\": \"...\", \"message\": \"...\"}}; progress goes to stderr.
Exit codes: 0 success, 1 error or a failed item, 2 invalid usage, unknown or ambiguous selection,
missing or wrong confirmation (kind confirmation_required, with confirmation and risks),
interactive mode without a terminal; 130/143 interrupted. See skills/progenes/references/cli-contract.md.";

/// Runs `worktree cleanup`.
///
/// # Errors
///
/// When the inventory cannot be built (not in a repository), output fails,
/// or the interactive modes have no terminal.
pub fn run(args: &CleanupArgs, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    let opts = &args.output;
    if !args.select.is_empty() {
        return super::agent::run(args, ctx);
    }
    if opts.json && opts.dry_run {
        return Err(dry_run_json_needs_selection("--select <WORKTREE>...").into());
    }
    if opts.list || opts.json {
        let inventory = scan_worktrees(ctx.runner, &ctx.cwd, &ctx.config).kind("git")?;
        if opts.json {
            write_json(ctx.out, &inventory).kind("output")?;
        } else {
            write_warnings(ctx.err, &inventory.warnings)?;
            ctx.out
                .write_all(worktree_table(&inventory.rows).as_bytes())?;
        }
        return Ok(Status::Success);
    }
    // Interactive and --dry-run both need a selection, hence a terminal:
    // checked before the (slow) inventory.
    ctx.ui.check().map_err(no_tty)?;
    let inventory = scan_worktrees(ctx.runner, &ctx.cwd, &ctx.config).kind("git")?;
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
