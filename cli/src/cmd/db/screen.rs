//! The `db cleanup` [`Screen`]: columns, colors, detail pane, the `o`
//! (orphans) and `A` (archived) shortcuts, and the deletion review.
//!
//! Every row is selectable: the inventory only holds deletable branches.
//! The review builds a [`NeonPlan`] and keeps it; on confirmation the caller
//! executes exactly that plan ([`DbScreen::take_plan`]).

use std::fmt::Write as _;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::plan::{
    NeonEvent, NeonPlan, NeonReport, in_use, picked_by_archived, picked_by_orphans, row_warnings,
};
use crate::cmd::interactive::lines_text;
use crate::model::neon_branch::{NeonBranchRow, NeonInventory};
use crate::model::risk::Confirmation;
use crate::output::neon_cells;
use crate::sys::gh::{PrLookup, PrState};
use crate::tui::app::{Review, Screen, ScreenKey};
use crate::tui::confirm::ConfirmKind;
use crate::tui::table::{Cell, ColumnSpec, TableRow, TableState};

/// Columns, in [`crate::output::NEON_HEADERS`] order. At 80 columns
/// WORKTREE is hidden (it is in the detail pane); BRANCH, STATE and ORPHAN
/// have the highest priorities.
pub const COLUMNS: [ColumnSpec; 7] = [
    ColumnSpec::new("BRANCH", 20).max(48).priority(9),
    ColumnSpec::new("STATE", 8).max(10).priority(9),
    ColumnSpec::new("UPDATED", 10).max(10).priority(5),
    ColumnSpec::new("GIT BRANCH", 10).max(32).priority(4),
    ColumnSpec::new("WORKTREE", 10).priority(1).grow(),
    ColumnSpec::new("PR", 10).max(12).priority(6),
    ColumnSpec::new("ORPHAN", 6).max(6).priority(9),
];

const STATE: usize = 1;
const GIT_BRANCH: usize = 3;
const WORKTREE: usize = 4;
const PR: usize = 5;
const ORPHAN: usize = 6;

fn yellow() -> Style {
    Style::new().fg(Color::Yellow)
}

fn green() -> Style {
    Style::new().fg(Color::Green)
}

fn dim() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

fn pr_is_open(row: &NeonBranchRow) -> bool {
    matches!(&row.pr, PrLookup::Found(pr) if pr.state == PrState::Open)
}

impl TableRow for NeonBranchRow {
    fn id(&self) -> usize {
        self.id
    }

    /// Same text as `--list`. Archived state dim yellow; orphan green
    /// (safe to delete); git branch, worktree and open PR yellow (in use).
    fn cells(&self) -> Vec<Cell> {
        neon_cells(self)
            .into_iter()
            .enumerate()
            .map(|(i, text)| {
                let style = match i {
                    STATE if self.branch.is_archived() => yellow().add_modifier(Modifier::DIM),
                    GIT_BRANCH if self.git_branch.is_some() => yellow(),
                    WORKTREE if self.worktree.is_some() => yellow(),
                    PR if pr_is_open(self) => yellow(),
                    ORPHAN if self.orphan => green(),
                    _ => Style::new(),
                };
                Cell::new(text).style(style)
            })
            .collect()
    }

    fn search_text(&self) -> String {
        let mut text = format!(
            "{} {} {}",
            self.branch.name, self.branch.id, self.branch.state
        );
        if let Some(branch) = &self.git_branch {
            let _ = write!(text, " {branch}");
        }
        if self.orphan {
            text.push_str(" orphan");
        }
        text
    }

    fn selectable(&self) -> Result<(), String> {
        Ok(())
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "es" }
}

/// Why `row` is or is not an orphan, one line.
#[must_use]
pub fn orphan_reason(row: &NeonBranchRow) -> String {
    if row.orphan {
        let pr = match &row.pr {
            PrLookup::Found(pr) => format!("PR #{} is {}", pr.number, pr.state.as_str()),
            _ => "no PR".to_owned(),
        };
        format!("orphan: no local git branch, no worktree, {pr}")
    } else {
        format!("not orphan: {}", row_warnings(row).join("; "))
    }
}

fn opt(value: Option<&str>) -> &str {
    value.unwrap_or("-")
}

/// The `db cleanup` screen.
pub struct DbScreen {
    inventory: NeonInventory,
    project: String,
    plan: Option<NeonPlan>,
    dry_run: bool,
}

impl DbScreen {
    /// Screen over `inventory` of Neon project `project`; `dry_run` only
    /// changes titles.
    #[must_use]
    pub fn new(inventory: NeonInventory, project: impl Into<String>, dry_run: bool) -> Self {
        Self {
            inventory,
            project: project.into(),
            plan: None,
            dry_run,
        }
    }

    #[must_use]
    pub fn inventory(&self) -> &NeonInventory {
        &self.inventory
    }

    /// The plan of the last review.
    #[must_use]
    pub fn plan(&self) -> Option<&NeonPlan> {
        self.plan.as_ref()
    }

    /// Takes the plan of the last review (to execute it).
    pub fn take_plan(&mut self) -> Option<NeonPlan> {
        self.plan.take()
    }

    fn title_count(&self, n: usize) -> String {
        let prefix = if self.dry_run {
            "Dry run: delete"
        } else {
            "Delete"
        };
        format!("{prefix} {n} Neon branch{}", plural(n))
    }
}

/// Each branch of `plan` (name, ID, state, the delete command) with its
/// warnings, after a header counting orphans and branches in use. Used by
/// the review dialog and printed by `--dry-run`.
#[must_use]
pub fn review_lines(plan: &NeonPlan) -> Vec<Line<'static>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let warn_bold = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);
    let orphans = plan.rows.iter().filter(|r| r.orphan).count();
    let archived = plan.rows.iter().filter(|r| r.branch.is_archived()).count();
    let used = plan.rows.iter().filter(|r| in_use(r)).count();
    let mut lines = vec![Line::raw(format!(
        "Orphans: {orphans} · archived: {archived} · in use: {used}"
    ))];
    if used > 0 {
        lines.push(Line::styled(
            format!(
                "⚠ {used} branch{} still in use (local git branch, worktree or open PR): its database goes with it.",
                plural(used)
            ),
            warn_bold,
        ));
    } else if plan.confirmation != Confirmation::Yes {
        lines.push(Line::styled(
            "⚠ Some links could not be checked: these branches may still be in use.",
            warn_bold,
        ));
    }
    lines.push(Line::raw(""));
    for row in &plan.rows {
        let state_style = if row.branch.is_archived() {
            yellow().add_modifier(Modifier::DIM)
        } else {
            Style::new()
        };
        let mut head = vec![
            Span::styled(format!("• {}", row.branch.name), bold),
            Span::raw("  "),
            Span::styled(format!("[{}]", row.branch.state), state_style),
        ];
        if row.orphan {
            head.push(Span::styled("  orphan", green()));
        }
        lines.push(Line::from(head));
        lines.push(Line::styled(
            format!("    neon branches delete {}", row.branch.id),
            dim(),
        ));
        let style = if in_use(row) { yellow() } else { dim() };
        for warning in row_warnings(row) {
            lines.push(Line::styled(format!("    ⚠ {warning}"), style));
        }
    }
    lines
}

/// [`review_lines`] as plain text (`--dry-run`).
#[must_use]
pub fn plan_text(plan: &NeonPlan) -> String {
    lines_text(&review_lines(plan))
}

/// Progress lines for `event`.
#[must_use]
pub fn event_lines(event: &NeonEvent) -> Vec<Line<'static>> {
    let ok = green();
    let bad = Style::new().fg(Color::Red);
    match event {
        NeonEvent::Started {
            name, branch_id, ..
        } => vec![Line::styled(
            format!("▸ {name} ({branch_id})"),
            Style::new().add_modifier(Modifier::BOLD),
        )],
        NeonEvent::Refused { reason, .. } => {
            vec![Line::styled(format!("  ✗ refused: {reason}"), bad)]
        }
        NeonEvent::Deleted { branch_id, .. } => vec![Line::styled(
            format!("  ✓ neon branches delete {branch_id}"),
            ok,
        )],
        NeonEvent::Failed {
            branch_id, error, ..
        } => {
            let mut lines = vec![Line::styled(
                format!("  ✗ neon branches delete {branch_id}"),
                bad,
            )];
            lines.extend(
                error
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| Line::styled(format!("      {l}"), bad)),
            );
            lines
        }
        NeonEvent::Retrying {
            attempt,
            max,
            delay,
            ..
        } => vec![Line::styled(
            format!(
                "  ↻ Neon project locked: attempt {attempt}/{max} in {}s",
                delay.as_secs()
            ),
            Style::new().add_modifier(Modifier::DIM),
        )],
    }
}

/// `N deleted, M failed` (+ ` · K not run (interrupted)`).
#[must_use]
pub fn summary(report: &NeonReport) -> String {
    let mut text = format!("{} deleted, {} failed", report.deleted, report.failed);
    if report.not_run > 0 {
        let _ = write!(text, " · {} not run (interrupted)", report.not_run);
    }
    text
}

impl Screen for DbScreen {
    type Row = NeonBranchRow;

    fn title(&self) -> String {
        let mode = if self.dry_run { " (dry run)" } else { "" };
        format!("db cleanup{mode} · {}", self.project)
    }

    fn columns(&self) -> &[ColumnSpec] {
        &COLUMNS
    }

    fn detail(&self, row: &NeonBranchRow) -> Vec<Line<'static>> {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let b = &row.branch;
        let mut lines = vec![
            Line::styled(b.name.clone(), bold),
            Line::raw(format!("id:       {}", b.id)),
            Line::raw(format!("state:    {}", b.state)),
            Line::raw(format!("created:  {}", opt(b.created_at.as_deref()))),
            Line::raw(format!("updated:  {}", opt(b.updated_at.as_deref()))),
            Line::raw(format!("parent:   {}", opt(b.parent_id.as_deref()))),
            Line::raw(format!(
                "git:      {}",
                row.git_branch.as_deref().unwrap_or("no local branch")
            )),
            Line::raw(format!(
                "worktree: {}",
                row.worktree
                    .as_ref()
                    .map_or_else(|| "none".to_owned(), |p| p.to_string_lossy().into_owned())
            )),
        ];
        lines.push(Line::raw(match &row.pr {
            PrLookup::Found(pr) => {
                format!("PR:       #{} {} {}", pr.number, pr.state.as_str(), pr.url)
            }
            PrLookup::None => "PR:       none".to_owned(),
            PrLookup::Unknown => "PR:       unknown (GitHub unavailable)".to_owned(),
        }));
        lines.push(Line::raw(""));
        let style = if row.orphan {
            green()
        } else if in_use(row) {
            yellow()
        } else {
            Style::new()
        };
        lines.push(Line::styled(orphan_reason(row), style));
        lines
    }

    fn review(&mut self, selected: &[&NeonBranchRow]) -> Result<Review, String> {
        let plan = NeonPlan::new(selected.iter().map(|&row| row.clone()).collect());
        let Some(confirm) = ConfirmKind::from_confirmation(plan.confirmation) else {
            self.plan = None;
            return Err("Nothing to do: no branch selected".to_owned());
        };
        let review = Review {
            title: self.title_count(plan.rows.len()),
            body: review_lines(&plan),
            confirm,
        };
        self.plan = Some(plan);
        Ok(review)
    }

    /// `o` selects the visible orphans, `A` the visible archived branches.
    fn on_key(&mut self, key: KeyEvent, table: &mut TableState<NeonBranchRow>) -> ScreenKey {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return ScreenKey::Ignored;
        }
        match key.code {
            KeyCode::Char('o') => {
                let added = table.select_visible_where(picked_by_orphans);
                ScreenKey::Status(format!("{added} more orphan(s) selected"))
            }
            KeyCode::Char('A') => {
                let added = table.select_visible_where(picked_by_archived);
                ScreenKey::Status(format!("{added} more archived branch(es) selected"))
            }
            _ => ScreenKey::Ignored,
        }
    }

    fn help(&self) -> Vec<(&'static str, &'static str)> {
        vec![("o", "orphans"), ("A", "archived")]
    }
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
