//! Status table of a running `worktree cleanup`: one line per plan item
//! (branch, state, path), updated from the executor's [`Event`]s. With
//! parallel removals a scrolling log would interleave items; the table keeps
//! each item on its line, in plan order.

use std::fmt::Write as _;
use std::path::Path;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::execute::{Event, Report};
use crate::plan::{Action, Plan};
use crate::tui::table::{Align, display_width, fit, truncate};

/// Widest BRANCH column; longer names are cut with `…`.
const MAX_BRANCH: usize = 32;
/// STATE column (fits `retrying Neon (5/5)`); failures and refusals run over
/// the PATH column with their reason.
const STATE_WIDTH: usize = 19;
/// Longest reason shown after `failed: ` / `refused: `.
const MAX_REASON: u16 = 72;

/// State of one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemState {
    Pending,
    Removing,
    /// Worktree removed, follow-ups not started (lane busy, shared branch).
    Removed,
    DeletingBranch,
    DeletingNeon,
    RetryingNeon {
        attempt: u32,
        max: u32,
    },
    Done,
    Failed(String),
    Refused(String),
    NotRun,
}

impl ItemState {
    /// The STATE cell.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Pending => "pending".to_owned(),
            Self::Removing => "removing".to_owned(),
            Self::Removed => "removed".to_owned(),
            Self::DeletingBranch => "deleting branch".to_owned(),
            Self::DeletingNeon => "deleting Neon".to_owned(),
            Self::RetryingNeon { attempt, max } => format!("retrying Neon ({attempt}/{max})"),
            Self::Done => "done".to_owned(),
            Self::Failed(reason) => format!("failed: {}", truncate(reason, MAX_REASON)),
            Self::Refused(reason) => format!("refused: {}", truncate(reason, MAX_REASON)),
            Self::NotRun => "not run".to_owned(),
        }
    }

    /// Pending and not run dim, in progress yellow, done green, failed and
    /// refused red.
    #[must_use]
    pub fn style(&self) -> Style {
        match self {
            Self::Pending | Self::NotRun => Style::new().add_modifier(Modifier::DIM),
            Self::Removing
            | Self::Removed
            | Self::DeletingBranch
            | Self::DeletingNeon
            | Self::RetryingNeon { .. } => Style::new().fg(Color::Yellow),
            Self::Done => Style::new().fg(Color::Green),
            Self::Failed(_) | Self::Refused(_) => Style::new().fg(Color::Red),
        }
    }

    /// Finished (successfully or not), or never started.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        matches!(
            self,
            Self::Done | Self::Failed(_) | Self::Refused(_) | Self::NotRun
        )
    }

    /// Started and not finished.
    #[must_use]
    pub fn is_running(&self) -> bool {
        !self.is_finished() && *self != Self::Pending
    }
}

/// The short reason of an executor error: what follows `failed with exit
/// code N: ` (the command's stderr) on its first line, else that line.
#[must_use]
pub fn short_reason(error: &str) -> String {
    let line = error
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let stderr = line.find("failed with exit code ").and_then(|at| {
        line[at..]
            .split_once(": ")
            .map(|(_, rest)| rest.trim())
            .filter(|rest| !rest.is_empty())
    });
    stderr.unwrap_or(line).to_owned()
}

#[derive(Debug, Clone)]
struct Row {
    id: usize,
    branch: String,
    path: String,
    state: ItemState,
}

/// One line per plan item, in plan order.
#[derive(Debug, Clone)]
pub struct StatusTable {
    rows: Vec<Row>,
}

impl StatusTable {
    /// Every item of `plan` pending; paths shown relative to `primary` when
    /// inside it.
    #[must_use]
    pub fn new(plan: &Plan, primary: &Path) -> Self {
        let rows = plan
            .items
            .iter()
            .map(|item| Row {
                id: item.row.id,
                branch: item
                    .row
                    .branch
                    .clone()
                    .unwrap_or_else(|| "(detached)".to_owned()),
                path: item
                    .row
                    .path
                    .strip_prefix(primary)
                    .ok()
                    .filter(|rel| !rel.as_os_str().is_empty())
                    .unwrap_or(&item.row.path)
                    .to_string_lossy()
                    .into_owned(),
                state: ItemState::Pending,
            })
            .collect();
        Self { rows }
    }

    /// State of row `id`, if it is in the plan.
    #[must_use]
    pub fn state(&self, id: usize) -> Option<&ItemState> {
        self.rows.iter().find(|r| r.id == id).map(|r| &r.state)
    }

    /// Applies one executor event.
    pub fn apply(&mut self, event: &Event) {
        let id = match event {
            Event::ItemStarted { id, .. }
            | Event::Refused { id, .. }
            | Event::ActionStarted { id, .. }
            | Event::ActionDone { id, .. }
            | Event::ActionFailed { id, .. }
            | Event::ActionSkipped { id, .. }
            | Event::Retrying { id, .. }
            | Event::ItemFinished { id, .. } => *id,
        };
        let Some(row) = self.rows.iter_mut().find(|r| r.id == id) else {
            return;
        };
        let next = match event {
            Event::ItemStarted { .. } => Some(ItemState::Removing),
            Event::Refused { reason, .. } => Some(ItemState::Refused(short_reason(reason))),
            Event::ActionStarted { action, .. } => Some(match action {
                Action::RemoveWorktree { .. } => ItemState::Removing,
                Action::DeleteBranch { .. } => ItemState::DeletingBranch,
                Action::DeleteNeonBranch { .. } => ItemState::DeletingNeon,
            }),
            Event::ActionDone {
                action: Action::RemoveWorktree { .. },
                ..
            } => Some(ItemState::Removed),
            Event::ActionFailed { error, .. } => Some(ItemState::Failed(short_reason(error))),
            Event::Retrying { attempt, max, .. } => Some(ItemState::RetryingNeon {
                attempt: *attempt,
                max: *max,
            }),
            Event::ItemFinished { ok: true, .. } => Some(ItemState::Done),
            Event::ItemFinished { ok: false, .. } if !row.state.is_finished() => {
                Some(ItemState::Failed("see the report".to_owned()))
            }
            Event::ActionDone { .. } | Event::ActionSkipped { .. } | Event::ItemFinished { .. } => {
                None
            }
        };
        if let Some(state) = next {
            row.state = state;
        }
    }

    /// After the run: items the report does not list were not run.
    pub fn finish(&mut self, report: &Report) {
        for row in &mut self.rows {
            if row.state == ItemState::Pending && report.details.iter().all(|d| d.id != row.id) {
                row.state = ItemState::NotRun;
            }
        }
    }

    /// `k/N done · j running`.
    #[must_use]
    pub fn header(&self) -> String {
        let done = self.rows.iter().filter(|r| r.state.is_finished()).count();
        let running = self.rows.iter().filter(|r| r.state.is_running()).count();
        let mut text = format!("{done}/{} done", self.rows.len());
        if running > 0 {
            let _ = write!(text, " · {running} running");
        }
        text
    }

    /// Column header, then one line per item: BRANCH, STATE (colored), PATH.
    /// A failure or refusal shows its reason instead of the path.
    #[must_use]
    pub fn lines(&self) -> Vec<Line<'static>> {
        let branch_width = self
            .rows
            .iter()
            .map(|r| display_width(&r.branch))
            .chain([display_width("BRANCH")])
            .max()
            .unwrap_or_default()
            .min(MAX_BRANCH);
        let width = |w: usize| u16::try_from(w).unwrap_or(u16::MAX);
        let mut lines = vec![Line::styled(
            format!(
                "{}  {}  PATH",
                fit("BRANCH", width(branch_width), Align::Left),
                fit("STATE", width(STATE_WIDTH), Align::Left)
            ),
            Style::new().add_modifier(Modifier::BOLD),
        )];
        for row in &self.rows {
            let branch = fit(&row.branch, width(branch_width), Align::Left);
            let mut spans = vec![Span::raw(format!("{branch}  "))];
            if matches!(row.state, ItemState::Failed(_) | ItemState::Refused(_)) {
                spans.push(Span::styled(row.state.text(), row.state.style()));
            } else {
                spans.push(Span::styled(
                    fit(&row.state.text(), width(STATE_WIDTH), Align::Left),
                    row.state.style(),
                ));
                spans.push(Span::styled(
                    format!("  {}", row.path),
                    Style::new().add_modifier(Modifier::DIM),
                ));
            }
            lines.push(Line::from(spans));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_reason_keeps_the_stderr_of_a_command_error() {
        assert_eq!(
            short_reason(
                "cannot delete Neon branch br-x: `neon branches delete br-x --project-id p` failed with exit code 1: neon: boom\nmore"
            ),
            "neon: boom"
        );
        assert_eq!(
            short_reason("\n  HEAD changed (a → b)\n"),
            "HEAD changed (a → b)"
        );
        assert_eq!(
            short_reason("`git` failed with exit code 1: "),
            "`git` failed with exit code 1:"
        );
    }

    #[test]
    fn states_count_as_running_or_finished() {
        assert!(!ItemState::Pending.is_running() && !ItemState::Pending.is_finished());
        assert!(ItemState::Removed.is_running());
        assert!(ItemState::RetryingNeon { attempt: 2, max: 5 }.is_running());
        assert!(ItemState::NotRun.is_finished() && ItemState::Refused("x".into()).is_finished());
        assert_eq!(
            ItemState::RetryingNeon { attempt: 5, max: 5 }.text().len(),
            STATE_WIDTH
        );
    }
}
