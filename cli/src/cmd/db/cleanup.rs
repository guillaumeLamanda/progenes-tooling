//! `progenes db cleanup`: `--list` and `--json` (the TUI comes in phase 6).

use anyhow::{Context as _, bail};

use crate::cmd::{Context, ListOrDryRun, Status};
use crate::model::neon_branch::scan_neon_branches;
use crate::output::{neon_table, write_warnings};

/// Runs `db cleanup`.
///
/// # Errors
///
/// When `NEON_PROJECT_ID` is missing, Neon cannot list branches, output
/// fails, or the mode is not implemented yet.
pub fn run(opts: &ListOrDryRun, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    if opts.dry_run {
        bail!("db cleanup --dry-run: not implemented yet (phase 6)");
    }
    if !opts.list && !opts.json {
        bail!("db cleanup: interactive mode not implemented yet (phase 6); use --list or --json");
    }
    let inventory = scan_neon_branches(ctx.runner, &ctx.cwd, &ctx.config)?;
    if opts.json {
        serde_json::to_writer_pretty(&mut *ctx.out, &inventory).context("cannot write JSON")?;
        writeln!(ctx.out)?;
    } else {
        write_warnings(ctx.err, &inventory.warnings)?;
        if inventory.rows.is_empty() {
            writeln!(ctx.out, "No deletable branches found.")?;
        } else {
            ctx.out.write_all(neon_table(&inventory.rows).as_bytes())?;
        }
    }
    Ok(Status::Success)
}
