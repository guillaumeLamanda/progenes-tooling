//! The `worktree cleanup` [`Screen`]: columns, colors, detail pane, per-row
//! options (local branch ☑, Neon branch ☑) and the plan review.
//!
//! The screen owns the inventory and the options of each row (by row id). The
//! review builds the [`Plan`] with [`build_plan`] and keeps it: on
//! confirmation the caller executes exactly that plan ([`WorktreeScreen::take_plan`]).

use std::collections::BTreeMap;
use std::fmt::Write as _;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

pub use crate::cmd::interactive::lines_text;
use crate::execute::{ActionOutcome, DEFAULT_JOBS, Event, Report};
use crate::model::risk::{Risk, RiskSet};
use crate::model::worktree::{NeonLink, WorktreeInventory, WorktreeRow};
use crate::output::{format_date, risk_cell, worktree_cells};
use crate::plan::{Action, Plan, RowOptions, Selection, SkipTarget, build_plan};
use crate::sys::gh::PrLookup;
use crate::sys::git::FileStatus;
use crate::tui::app::{Review, Screen};
use crate::tui::checklist::{Checklist, ChecklistItem};
use crate::tui::confirm::ConfirmKind;
use crate::tui::table::{Cell, ColumnSpec, TableRow};

/// Columns, in [`crate::output::WORKTREE_HEADERS`] order. The layout shrinks
/// every column to its `min` before hiding any, so the mins decide what
/// stays: at 80 columns PATH, LAST COMMIT and NEON are hidden (shown in the
/// detail pane) and BRANCH, FILES, AHEAD/BEHIND, PR, STATE and RISK stay.
pub const COLUMNS: [ColumnSpec; 9] = [
    ColumnSpec::new("BRANCH", 18).max(48).priority(9),
    ColumnSpec::new("FILES", 10).max(11).priority(8),
    ColumnSpec::new("AHEAD/BEHIND", 7)
        .max(12)
        .priority(4)
        .right(),
    ColumnSpec::new("PR", 4).max(7).priority(7).right(),
    ColumnSpec::new("STATE", 7).max(7).priority(5),
    ColumnSpec::new("RISK", 15).max(32).priority(8),
    ColumnSpec::new("NEON", 5).max(9).priority(3),
    ColumnSpec::new("LAST COMMIT", 11).max(44).priority(2),
    ColumnSpec::new("PATH", 10).priority(1).grow(),
];

/// Files listed in the detail pane before "…and N more".
const MAX_FILES: usize = 10;
/// Files listed per worktree in the review before "…and N more".
const MAX_REVIEW_FILES: usize = 5;

const LABEL_BRANCH: &str = "Delete local branch";
const LABEL_NEON: &str = "Delete Neon branch";

/// Color of a risk set, by its most severe risk: safe green,
/// unmerged/default-branch yellow, dirty/locked/current red, prunable dim.
#[must_use]
pub fn risk_style(risks: &RiskSet) -> Style {
    match risks.most_severe() {
        None => Style::new().fg(Color::Green),
        Some(Risk::Prunable) => Style::new().add_modifier(Modifier::DIM),
        Some(Risk::Unmerged | Risk::DefaultBranch) => Style::new().fg(Color::Yellow),
        Some(Risk::Dirty | Risk::Locked | Risk::Current) => Style::new().fg(Color::Red),
        Some(Risk::Primary) => Style::new(),
    }
}

impl TableRow for WorktreeRow {
    fn id(&self) -> usize {
        self.id
    }

    fn cells(&self) -> Vec<Cell> {
        let risk_index = 5;
        worktree_cells(self)
            .into_iter()
            .enumerate()
            .map(|(i, text)| {
                let cell = Cell::new(text);
                if i == risk_index && !self.is_primary {
                    cell.style(risk_style(&self.risks))
                } else {
                    cell
                }
            })
            .collect()
    }

    fn search_text(&self) -> String {
        format!(
            "{} {} {}",
            self.branch.as_deref().unwrap_or("(detached)"),
            self.path.to_string_lossy(),
            risk_cell(self)
        )
    }

    fn selectable(&self) -> Result<(), String> {
        if self.is_primary {
            Err("primary checkout cannot be removed".to_owned())
        } else {
            Ok(())
        }
    }
}

/// What a risk implies for the removal of `row`.
#[must_use]
pub fn risk_implication(risk: Risk, row: &WorktreeRow) -> String {
    match risk {
        Risk::Prunable => "directory already gone: only git's record is removed".to_owned(),
        Risk::Unmerged => {
            "no merged PR with this HEAD: commits may exist only in this branch".to_owned()
        }
        Risk::DefaultBranch => "default-branch checkout: the branch itself is kept".to_owned(),
        Risk::Dirty => match &row.files {
            FileStatus::Dirty(files) => format!(
                "{} changed or untracked file(s) will be lost (--force)",
                files.len()
            ),
            _ => "status unreadable: any change in it will be lost (--force)".to_owned(),
        },
        Risk::Locked => format!(
            "locked{}: the lock is overridden (--force --force)",
            lock_reason(row)
        ),
        Risk::Current => {
            "your shell is in this worktree: it will be left in a deleted directory".to_owned()
        }
        Risk::Primary => "main checkout: cannot be removed".to_owned(),
    }
}

fn lock_reason(row: &WorktreeRow) -> String {
    match row.locked.as_deref() {
        Some("") | None => String::new(),
        Some(reason) => format!(" ({reason})"),
    }
}

/// The command an action runs, spelled out (`--force` flags, `-d`/`-D`).
#[must_use]
pub fn action_text(action: &Action) -> String {
    match action {
        Action::RemoveWorktree { path, force } => format!(
            "git worktree remove {}{}",
            "--force ".repeat(usize::from(*force)),
            path.to_string_lossy()
        ),
        Action::DeleteBranch { name, force } => {
            format!("git branch {} {name}", if *force { "-D" } else { "-d" })
        }
        Action::DeleteNeonBranch { id, name } => format!("neon branches delete {id} ({name})"),
    }
}

/// Why `action` needs care, if it does.
fn action_note(action: &Action) -> Option<&'static str> {
    match action {
        Action::RemoveWorktree { force: 1, .. } => Some("discards changes"),
        Action::RemoveWorktree { force: 2.., .. } => Some("overrides the lock, discards changes"),
        Action::DeleteBranch { force: true, .. } => Some("not merged into the default branch"),
        _ => None,
    }
}

fn branch_label(row: &WorktreeRow) -> String {
    row.branch
        .clone()
        .unwrap_or_else(|| "(detached)".to_owned())
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(7).collect()
}

fn files_lines(files: &FileStatus, prunable: bool) -> Vec<Line<'static>> {
    match files {
        FileStatus::Clean => vec![Line::raw("files:    clean")],
        FileStatus::Unreadable if prunable => {
            vec![Line::raw("files:    directory missing")]
        }
        FileStatus::Unreadable => vec![Line::raw("files:    status unreadable")],
        FileStatus::Dirty(list) => {
            let mut lines = vec![Line::raw(format!("files:    {} changed", list.len()))];
            for file in list.iter().take(MAX_FILES) {
                let path = match &file.orig_path {
                    Some(orig) => {
                        format!(
                            "{} → {}",
                            orig.to_string_lossy(),
                            file.path.to_string_lossy()
                        )
                    }
                    None => file.path.to_string_lossy().into_owned(),
                };
                lines.push(Line::raw(format!("  {} {path}", file.code)));
            }
            if list.len() > MAX_FILES {
                lines.push(Line::raw(format!("  …and {} more", list.len() - MAX_FILES)));
            }
            lines
        }
    }
}

fn pr_lines(row: &WorktreeRow) -> Vec<Line<'static>> {
    match &row.pr {
        PrLookup::Found(pr) => {
            let head = row.head.as_deref().unwrap_or("");
            let mut lines = vec![Line::raw(format!(
                "PR:       #{} {} {}",
                pr.number,
                pr.state.as_str(),
                pr.url
            ))];
            if !pr.matches_head(head) {
                lines.push(Line::raw(format!(
                    "          {}*: PR head {} ≠ local HEAD {}: local commits are not in the PR",
                    pr.state.as_str(),
                    short_sha(&pr.head_oid),
                    short_sha(head)
                )));
            }
            lines
        }
        PrLookup::None => vec![Line::raw("PR:       none")],
        PrLookup::Unknown => vec![Line::raw("PR:       unknown (GitHub unavailable)")],
    }
}

fn neon_text(neon: &NeonLink) -> String {
    match neon {
        NeonLink::NotConfigured => "not configured (NEON_PROJECT_ID)".to_owned(),
        NeonLink::NoBranch => "none (detached HEAD)".to_owned(),
        NeonLink::Unknown { error } => format!("unknown: {error}"),
        NeonLink::Missing { name } => format!("{name} does not exist"),
        NeonLink::Exists { branch } => {
            let mut text = format!("{} ({}, {})", branch.name, branch.id, branch.state);
            if !branch.is_deletable() {
                text.push_str(", default/protected: never deleted");
            }
            text
        }
    }
}

/// The `worktree cleanup` screen.
pub struct WorktreeScreen {
    inventory: WorktreeInventory,
    options: BTreeMap<usize, RowOptions>,
    plan: Option<Plan>,
    dry_run: bool,
    jobs: usize,
}

impl WorktreeScreen {
    /// Screen over `inventory`; `dry_run` only changes titles.
    #[must_use]
    pub fn new(inventory: WorktreeInventory, dry_run: bool) -> Self {
        Self {
            inventory,
            options: BTreeMap::new(),
            plan: None,
            dry_run,
            jobs: DEFAULT_JOBS,
        }
    }

    /// Parallel removals announced by the review (`--jobs`).
    #[must_use]
    pub fn with_jobs(mut self, jobs: usize) -> Self {
        self.jobs = jobs.max(1);
        self
    }

    #[must_use]
    pub fn inventory(&self) -> &WorktreeInventory {
        &self.inventory
    }

    /// Options of row `id` (defaults: both checked, D3).
    #[must_use]
    pub fn row_options(&self, id: usize) -> RowOptions {
        self.options.get(&id).copied().unwrap_or_default()
    }

    /// The plan of the last review.
    #[must_use]
    pub fn plan(&self) -> Option<&Plan> {
        self.plan.as_ref()
    }

    /// Takes the plan of the last review (to execute it).
    pub fn take_plan(&mut self) -> Option<Plan> {
        self.plan.take()
    }

    /// Why the local branch of `row` cannot be deleted, if so.
    #[must_use]
    pub fn branch_disabled(&self, row: &WorktreeRow) -> Option<String> {
        let Some(branch) = &row.branch else {
            return Some("detached HEAD: no branch".to_owned());
        };
        if row.is_default_branch {
            return Some(format!("{branch} is the default branch"));
        }
        self.inventory
            .rows
            .iter()
            .find(|r| r.id != row.id && r.branch.as_ref() == Some(branch))
            .map(|other| format!("also checked out in {}", other.path.to_string_lossy()))
    }

    /// Why the Neon branch of `row` cannot be deleted, if so.
    #[must_use]
    pub fn neon_disabled(&self, row: &WorktreeRow) -> Option<String> {
        match &row.neon {
            NeonLink::NotConfigured => Some("Neon is not configured".to_owned()),
            NeonLink::NoBranch => Some("detached HEAD: no branch".to_owned()),
            NeonLink::Unknown { .. } => Some("Neon branches unknown".to_owned()),
            NeonLink::Missing { name } => Some(format!("no Neon branch {name}")),
            NeonLink::Exists { branch } if !branch.is_deletable() => {
                Some("default or protected Neon branch".to_owned())
            }
            NeonLink::Exists { .. } => self.branch_disabled(row),
        }
    }

    fn option_line(label: &str, checked: bool, disabled: Option<String>) -> Line<'static> {
        match disabled {
            Some(reason) => Line::raw(format!("  [ ] {label} ({reason})")),
            None => Line::raw(format!("  [{}] {label}", if checked { "x" } else { " " })),
        }
    }

    fn title_count(&self, n: usize) -> String {
        let prefix = if self.dry_run {
            "Dry run: remove"
        } else {
            "Remove"
        };
        format!("{prefix} {n} worktree{}", if n == 1 { "" } else { "s" })
    }
}

/// Every item of `plan` with its actions (force flags spelled out), its risks
/// and what they imply, skipped deletions with their reason, then the union
/// of risks. Used by the review dialog and printed by `--dry-run`.
#[must_use]
pub fn review_lines(plan: &Plan, jobs: usize) -> Vec<Line<'static>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().add_modifier(Modifier::DIM);
    let warn = Style::new().fg(Color::Red);
    let mut lines = review_header(plan, jobs);
    for item in &plan.items {
        let row = &item.row;
        lines.push(Line::from(vec![
            Span::styled(format!("• {}", branch_label(row)), bold),
            Span::raw("  "),
            Span::styled(format!("[{}]", row.risks.label()), risk_style(&row.risks)),
        ]));
        lines.push(Line::styled(
            format!("  {}", row.path.to_string_lossy()),
            dim,
        ));
        for action in &item.actions {
            let mut spans = vec![Span::raw(format!("    {}", action_text(action)))];
            if let Some(note) = action_note(action) {
                spans.push(Span::styled(format!("  ({note})"), dim));
            }
            lines.push(Line::from(spans));
        }
        for skip in plan.skipped.iter().filter(|s| s.id == row.id) {
            let target = match skip.target {
                SkipTarget::Worktree => "worktree",
                SkipTarget::Branch => "local branch",
                SkipTarget::NeonBranch => "Neon branch",
            };
            lines.push(Line::styled(
                format!("    keep {target}: {}", skip.reason),
                dim,
            ));
        }
        for risk in row.risks.iter() {
            let style = match risk {
                Risk::Current | Risk::Dirty | Risk::Locked => warn,
                Risk::Prunable => dim,
                _ => Style::new().fg(Color::Yellow),
            };
            let mark = if matches!(risk, Risk::Current | Risk::Dirty) {
                "⚠"
            } else {
                "-"
            };
            lines.push(Line::styled(
                format!("    {mark} {risk}: {}", risk_implication(risk, row)),
                style,
            ));
            if risk == Risk::Dirty
                && let FileStatus::Dirty(files) = &row.files
            {
                for file in files.iter().take(MAX_REVIEW_FILES) {
                    lines.push(Line::styled(
                        format!("        {} {}", file.code, file.path.to_string_lossy()),
                        dim,
                    ));
                }
                if files.len() > MAX_REVIEW_FILES {
                    lines.push(Line::styled(
                        format!("        …and {} more", files.len() - MAX_REVIEW_FILES),
                        dim,
                    ));
                }
            }
        }
    }
    let item_ids: Vec<usize> = plan.items.iter().map(|i| i.row.id).collect();
    for skip in plan.skipped.iter().filter(|s| !item_ids.contains(&s.id)) {
        lines.push(Line::styled(
            format!("• row {} skipped: {}", skip.id, skip.reason),
            dim,
        ));
    }
    lines
}

/// Union of risks, then the warnings that must be seen without scrolling:
/// the current worktree, and how many changed files will be lost.
fn review_header(plan: &Plan, jobs: usize) -> Vec<Line<'static>> {
    let warn = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);
    let risks = if plan.risks.is_safe() {
        "none (safe)".to_owned()
    } else {
        plan.risks
            .iter()
            .map(Risk::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut lines = vec![Line::from(vec![
        Span::raw("Risks: "),
        Span::styled(risks, risk_style(&plan.risks)),
    ])];
    if plan.risks.contains(Risk::Current) {
        lines.push(Line::styled(
            "⚠ The current worktree is removed: your shell will be left in a deleted directory (cd elsewhere afterwards).",
            warn,
        ));
    }
    let dirty: Vec<&FileStatus> = plan
        .items
        .iter()
        .filter(|item| item.row.risks.contains(Risk::Dirty))
        .map(|item| &item.row.files)
        .collect();
    if !dirty.is_empty() {
        let files: usize = dirty
            .iter()
            .map(|f| match f {
                FileStatus::Dirty(list) => list.len(),
                _ => 0,
            })
            .sum();
        let unreadable = dirty
            .iter()
            .filter(|f| !matches!(f, FileStatus::Dirty(_)))
            .count();
        let mut text = format!(
            "⚠ {files} changed or untracked file(s) will be lost in {} worktree(s)",
            dirty.len()
        );
        if unreadable > 0 {
            let _ = write!(text, ", plus {unreadable} with an unreadable status");
        }
        text.push('.');
        lines.push(Line::styled(text, warn));
    }
    lines.push(Line::raw(jobs_text(jobs)));
    lines.push(Line::raw(""));
    lines
}

/// How the removals run, for the review: `Up to 4 removals in parallel
/// (--jobs 4); …`.
#[must_use]
pub fn jobs_text(jobs: usize) -> String {
    if jobs > 1 {
        format!(
            "Up to {jobs} removals in parallel (--jobs {jobs}); local branch and Neon deletions run one at a time."
        )
    } else {
        "One removal at a time (--jobs 1).".to_owned()
    }
}

/// [`review_lines`] as plain text (`--dry-run`).
#[must_use]
pub fn plan_text(plan: &Plan, jobs: usize) -> String {
    lines_text(&review_lines(plan, jobs))
}

/// Progress lines for `event` (none for some events).
#[must_use]
pub fn event_lines(event: &Event) -> Vec<Line<'static>> {
    let ok = Style::new().fg(Color::Green);
    let bad = Style::new().fg(Color::Red);
    let dim = Style::new().add_modifier(Modifier::DIM);
    match event {
        Event::ItemStarted { path, .. } => vec![Line::styled(
            format!("▸ {}", path.to_string_lossy()),
            Style::new().add_modifier(Modifier::BOLD),
        )],
        Event::Refused { reason, .. } => {
            vec![Line::styled(format!("  ✗ refused: {reason}"), bad)]
        }
        Event::ActionStarted { .. } | Event::ItemFinished { .. } => Vec::new(),
        Event::ActionDone { action, .. } => {
            vec![Line::styled(format!("  ✓ {}", action_text(action)), ok)]
        }
        Event::ActionFailed { action, error, .. } => {
            let mut lines = vec![Line::styled(format!("  ✗ {}", action_text(action)), bad)];
            lines.extend(
                error
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| Line::styled(format!("      {l}"), bad)),
            );
            lines
        }
        Event::ActionSkipped { action, reason, .. } => vec![Line::styled(
            format!("  - {}: {reason}", action_text(action)),
            dim,
        )],
        Event::Retrying {
            attempt,
            max,
            delay,
            ..
        } => vec![Line::styled(
            format!(
                "  ↻ Neon project locked: attempt {attempt}/{max} in {}s",
                delay.as_secs()
            ),
            dim,
        )],
    }
}

/// The final report in plan order: each started item with its outcome
/// (the lines of [`event_lines`]), then the items not run.
#[must_use]
pub fn report_lines(plan: &Plan, report: &Report) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for detail in &report.details {
        let id = detail.id;
        let mut events = vec![Event::ItemStarted {
            id,
            path: detail.path.clone(),
        }];
        if let Some(reason) = &detail.refused {
            events.push(Event::Refused {
                id,
                reason: reason.clone(),
            });
        }
        for (action, outcome) in &detail.actions {
            let action = action.clone();
            events.push(match outcome {
                ActionOutcome::Done => Event::ActionDone { id, action },
                ActionOutcome::Failed(error) => Event::ActionFailed {
                    id,
                    action,
                    error: error.clone(),
                },
                ActionOutcome::Skipped(reason) => Event::ActionSkipped {
                    id,
                    action,
                    reason: reason.clone(),
                },
            });
        }
        lines.extend(events.iter().flat_map(event_lines));
    }
    let dim = Style::new().add_modifier(Modifier::DIM);
    for item in plan
        .items
        .iter()
        .filter(|item| report.details.iter().all(|d| d.id != item.row.id))
    {
        lines.push(Line::styled(
            format!("▸ {}", item.row.path.to_string_lossy()),
            dim,
        ));
        lines.push(Line::styled("  - not run (interrupted)", dim));
    }
    lines
}

/// `N removed, M failed · local branches deleted: X · Neon branches deleted: Y`
/// (+ `· K not run (interrupted)`).
#[must_use]
pub fn summary(report: &Report) -> String {
    let mut text = format!(
        "{} removed, {} failed · local branches deleted: {} · Neon branches deleted: {}",
        report.removed,
        report.failed,
        report.branches_deleted(),
        report.neon_deleted()
    );
    if report.not_run > 0 {
        let _ = write!(text, " · {} not run (interrupted)", report.not_run);
    }
    text
}

impl Screen for WorktreeScreen {
    type Row = WorktreeRow;

    fn title(&self) -> String {
        let name = self
            .inventory
            .primary
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let mode = if self.dry_run { " (dry run)" } else { "" };
        format!("worktree cleanup{mode} · {name}")
    }

    fn columns(&self) -> &[ColumnSpec] {
        &COLUMNS
    }

    fn detail(&self, row: &WorktreeRow) -> Vec<Line<'static>> {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let mut lines = vec![Line::styled(branch_label(row), bold)];
        lines.push(Line::raw(format!(
            "path:     {}",
            row.path.to_string_lossy()
        )));
        lines.push(Line::raw(format!(
            "HEAD:     {}",
            row.head
                .as_deref()
                .map_or_else(|| "-".to_owned(), short_sha)
        )));
        lines.extend(files_lines(&row.files, row.prunable.is_some()));
        lines.push(Line::raw(format!(
            "upstream: {}",
            row.ahead_behind.map_or_else(
                || "none".to_owned(),
                |ab| format!("{} ahead, {} behind", ab.ahead, ab.behind)
            )
        )));
        if let Some(commit) = &row.last_commit {
            lines.push(Line::raw(format!(
                "commit:   {} {} {}",
                short_sha(&commit.sha),
                format_date(commit.unix_time),
                commit.subject
            )));
        }
        lines.extend(pr_lines(row));
        lines.push(Line::raw(format!("Neon:     {}", neon_text(&row.neon))));
        if row.locked.is_some() {
            let reason = match row.locked.as_deref() {
                Some("") | None => "(no reason given)",
                Some(reason) => reason,
            };
            lines.push(Line::raw(format!("locked:   {reason}")));
        }
        lines.push(Line::raw(""));
        if row.is_primary {
            lines.push(Line::styled(
                "blocked: primary checkout cannot be removed",
                bold,
            ));
            return lines;
        }
        if row.risks.is_safe() {
            lines.push(Line::styled("risk: safe", risk_style(&row.risks)));
        } else {
            lines.push(Line::styled("risks:", bold));
            for risk in row.risks.iter() {
                lines.push(Line::styled(
                    format!("  {risk}: {}", risk_implication(risk, row)),
                    risk_style(&std::iter::once(risk).collect()),
                ));
            }
        }
        let options = self.row_options(row.id);
        lines.push(Line::styled("options (o):", bold));
        lines.push(Self::option_line(
            LABEL_BRANCH,
            options.delete_branch,
            self.branch_disabled(row),
        ));
        lines.push(Self::option_line(
            LABEL_NEON,
            options.delete_neon,
            self.neon_disabled(row),
        ));
        lines
    }

    fn options(&self, row: &WorktreeRow) -> Option<Checklist> {
        if row.is_primary {
            return None;
        }
        let options = self.row_options(row.id);
        let item = |label: &str, checked: bool, disabled: Option<String>| match disabled {
            Some(reason) => ChecklistItem::disabled(label, false, reason),
            None => ChecklistItem::new(label, checked),
        };
        Some(Checklist::new(
            branch_label(row),
            vec![
                item(
                    LABEL_BRANCH,
                    options.delete_branch,
                    self.branch_disabled(row),
                ),
                item(LABEL_NEON, options.delete_neon, self.neon_disabled(row)),
            ],
        ))
    }

    /// Disabled items keep their default (`true`): the plan then states why
    /// it keeps the branch, and stays the single authority.
    fn apply_options(&mut self, row_id: usize, options: &Checklist) {
        let value = |i: usize| {
            options
                .items()
                .get(i)
                .is_none_or(|item| item.disabled.is_some() || item.checked)
        };
        self.options.insert(
            row_id,
            RowOptions {
                delete_branch: value(0),
                delete_neon: value(1),
            },
        );
    }

    fn review(&mut self, selected: &[&WorktreeRow]) -> Result<Review, String> {
        let selection: Vec<Selection> = selected
            .iter()
            .map(|row| Selection {
                id: row.id,
                options: self.row_options(row.id),
            })
            .collect();
        let plan = build_plan(&self.inventory, &selection);
        let Some(confirm) = ConfirmKind::from_confirmation(plan.confirmation) else {
            self.plan = None;
            return Err("Nothing to do: no removable worktree selected".to_owned());
        };
        let review = Review {
            title: self.title_count(plan.items.len()),
            body: review_lines(&plan, self.jobs),
            confirm,
        };
        self.plan = Some(plan);
        Ok(review)
    }
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
