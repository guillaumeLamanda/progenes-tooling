//! `progenes worktree cleanup`: `--list` and `--json` (the TUI comes in phase 5).

use anyhow::{Context as _, bail};

use crate::cmd::{Context, ListOrDryRun};
use crate::model::worktree::scan_worktrees;
use crate::output::{worktree_table, write_warnings};

/// Runs `worktree cleanup`.
///
/// # Errors
///
/// When the inventory cannot be built (not in a repository), output fails,
/// or the mode is not implemented yet.
pub fn run(opts: &ListOrDryRun, ctx: &mut Context<'_>) -> anyhow::Result<()> {
    if opts.dry_run {
        bail!("worktree cleanup --dry-run: not implemented yet (phase 5)");
    }
    if !opts.list && !opts.json {
        bail!(
            "worktree cleanup: interactive mode not implemented yet (phase 5); use --list or --json"
        );
    }
    let inventory = scan_worktrees(ctx.runner, &ctx.cwd, &ctx.config)?;
    if opts.json {
        serde_json::to_writer_pretty(&mut *ctx.out, &inventory).context("cannot write JSON")?;
        writeln!(ctx.out)?;
    } else {
        write_warnings(ctx.err, &inventory.warnings)?;
        ctx.out
            .write_all(worktree_table(&inventory.rows).as_bytes())?;
    }
    Ok(())
}
