//! `progenes db list`: every Neon branch of the project.
//!
//! Text: a table with columns sized like the other `--list` outputs (plain
//! text, no colors, so `NO_COLOR` has nothing to remove). `--json`:
//! `{"project_id", "branches": [...]}`.

use serde::Serialize;

use super::{Failure, KindExt as _, finish, require_project};
use crate::cmd::{Context, ListFormat, Status};
use crate::output::render_table;
use crate::sys::neon::{Neon, NeonBranch};

pub const HELP: &str = "\
Examples:
  progenes db list          # table: BRANCH  ID  STATE  FLAGS  PARENT  CREATED  UPDATED
  progenes db list --json   # {\"project_id\": \"...\", \"branches\": [{\"id\", \"name\", \"parent_id\", \"default\", \"protected\", \"state\", \"created_at\", \"updated_at\"}]}

Read-only. Exit codes: 0, 1 on error, 2 invalid usage (with --json: {\"error\": {...}} on stdout).
See skills/progenes/references/cli-contract.md.";

pub const HEADERS: [&str; 7] = [
    "BRANCH", "ID", "STATE", "FLAGS", "PARENT", "CREATED", "UPDATED",
];

/// `db list --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListReport {
    pub project_id: String,
    /// Default branch first, then by name.
    pub branches: Vec<NeonBranch>,
}

/// Runs `db list`.
///
/// # Errors
///
/// Without `--json`: missing project or Neon failure.
pub fn run(opts: &ListFormat, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    let result = list(ctx);
    finish(
        ctx,
        opts.json,
        result,
        |r, ctx| {
            if r.branches.is_empty() {
                writeln!(ctx.out, "No Neon branches found.")?;
            } else {
                ctx.out.write_all(table(&r.branches).as_bytes())?;
            }
            Ok(())
        },
        |_| Status::Success,
    )
}

/// Reads and sorts the branches.
///
/// # Errors
///
/// A tagged [`Failure`].
pub fn list(ctx: &Context<'_>) -> Result<ListReport, Failure> {
    let project_id = require_project(ctx)?;
    let mut branches = Neon::new(ctx.runner).branches(&project_id).kind("neon")?;
    branches.sort_by(|a, b| b.default.cmp(&a.default).then_with(|| a.name.cmp(&b.name)));
    Ok(ListReport {
        project_id,
        branches,
    })
}

/// The text table. PARENT is the parent's name when it is in the list, else
/// its ID; dates are `YYYY-MM-DD` (as Neon gives them, UTC).
#[must_use]
pub fn table(branches: &[NeonBranch]) -> String {
    let day = |d: Option<&str>| d.map_or_else(|| "-".to_owned(), |d| d.chars().take(10).collect());
    let rows: Vec<Vec<String>> = branches
        .iter()
        .map(|b| {
            let mut flags = Vec::new();
            if b.default {
                flags.push("default");
            }
            if b.protected {
                flags.push("protected");
            }
            let parent = b.parent_id.as_deref().map_or_else(
                || "-".to_owned(),
                |id| {
                    branches
                        .iter()
                        .find(|p| p.id == id)
                        .map_or_else(|| id.to_owned(), |p| p.name.clone())
                },
            );
            vec![
                b.name.clone(),
                b.id.clone(),
                b.state.clone(),
                if flags.is_empty() {
                    "-".to_owned()
                } else {
                    flags.join(",")
                },
                parent,
                day(b.created_at.as_deref()),
                day(b.updated_at.as_deref()),
            ]
        })
        .collect();
    render_table(&HEADERS, &rows)
}
