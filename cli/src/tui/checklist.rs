//! Per-row checkable options (e.g. "delete local branch", "delete Neon
//! branch"). Labels, defaults and disabled reasons come from the caller.

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget};

use super::popup_area;
use super::theme::Theme;

/// One option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecklistItem {
    /// What the option does.
    pub label: String,
    /// Current value.
    pub checked: bool,
    /// `Some(reason)`: the value cannot change (shown next to the label).
    pub disabled: Option<String>,
}

impl ChecklistItem {
    /// Enabled option.
    #[must_use]
    pub fn new(label: impl Into<String>, checked: bool) -> Self {
        Self {
            label: label.into(),
            checked,
            disabled: None,
        }
    }

    /// Option that cannot be changed, with the reason.
    #[must_use]
    pub fn disabled(label: impl Into<String>, checked: bool, reason: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            checked,
            disabled: Some(reason.into()),
        }
    }
}

/// Result of a key in a [`Checklist`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChecklistOutcome {
    /// Still open; optional status message (e.g. why an item is disabled).
    Pending(Option<String>),
    /// Enter: keep the current values.
    Apply,
    /// Esc: the caller discards the edited copy.
    Cancel,
}

/// A titled list of options with a cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checklist {
    /// Popup title (e.g. the row's branch).
    pub title: String,
    items: Vec<ChecklistItem>,
    cursor: usize,
}

impl Checklist {
    /// Cursor on the first item.
    #[must_use]
    pub fn new(title: impl Into<String>, items: Vec<ChecklistItem>) -> Self {
        Self {
            title: title.into(),
            items,
            cursor: 0,
        }
    }

    /// Every item, in order.
    #[must_use]
    pub fn items(&self) -> &[ChecklistItem] {
        &self.items
    }

    /// Value of item `index` (`false` when out of range).
    #[must_use]
    pub fn checked(&self, index: usize) -> bool {
        self.items.get(index).is_some_and(|item| item.checked)
    }

    /// Item under the cursor.
    #[must_use]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Flips the item under the cursor; returns its new value.
    ///
    /// # Errors
    ///
    /// The disabled reason; nothing changes.
    pub fn toggle(&mut self) -> Result<bool, String> {
        let item = self
            .items
            .get_mut(self.cursor)
            .ok_or_else(|| "no option".to_owned())?;
        if let Some(reason) = &item.disabled {
            return Err(format!("{}: {reason}", item.label));
        }
        item.checked = !item.checked;
        Ok(item.checked)
    }

    /// ↑/↓/k/j move, Space/Tab toggle, Enter apply, Esc cancel.
    pub fn handle_key(&mut self, key: KeyEvent) -> ChecklistOutcome {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(self.items.len().saturating_sub(1));
            }
            KeyCode::Char(' ') | KeyCode::Tab => {
                if let Err(reason) = self.toggle() {
                    return ChecklistOutcome::Pending(Some(reason));
                }
            }
            KeyCode::Enter => return ChecklistOutcome::Apply,
            KeyCode::Esc => return ChecklistOutcome::Cancel,
            _ => {}
        }
        ChecklistOutcome::Pending(None)
    }

    /// Draws the checklist as a centered popup over `area`.
    pub fn render(&self, area: Rect, buf: &mut Buffer, theme: Theme) {
        let mut lines: Vec<Line<'static>> = self
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let mark = if item.checked { "[x] " } else { "[ ] " };
                let mut spans = vec![Span::raw(mark), Span::raw(item.label.clone())];
                if let Some(reason) = &item.disabled {
                    spans.push(Span::styled(format!(" ({reason})"), theme.dim()));
                }
                let mut style = Style::new();
                if item.disabled.is_some() {
                    style = style.patch(theme.dim());
                }
                if i == self.cursor {
                    style = style.patch(theme.cursor());
                }
                Line::from(spans).style(style)
            })
            .collect();
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            "Space toggle · Enter apply · Esc cancel",
            theme.dim(),
        ));
        let lines = theme.lines(&lines);
        let width = lines.iter().map(Line::width).max().unwrap_or(0) + 4;
        let popup = popup_area(area, width, lines.len() + 2);
        Clear.render(popup, buf);
        Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(Line::styled(format!(" {} ", self.title), theme.header())),
            )
            .render(popup, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn list() -> Checklist {
        Checklist::new(
            "feature/x",
            vec![
                ChecklistItem::new("delete local branch", true),
                ChecklistItem::disabled("delete Neon branch", false, "no Neon branch"),
            ],
        )
    }

    #[test]
    fn toggles_enabled_items_and_moves() {
        let mut c = list();
        assert_eq!(
            c.handle_key(key(KeyCode::Char(' '))),
            ChecklistOutcome::Pending(None)
        );
        assert!(!c.checked(0));
        c.handle_key(key(KeyCode::Tab));
        assert!(c.checked(0));
        c.handle_key(key(KeyCode::Down));
        c.handle_key(key(KeyCode::Char('j')));
        assert_eq!(c.cursor(), 1);
        c.handle_key(key(KeyCode::Char('k')));
        assert_eq!(c.cursor(), 0);
    }

    #[test]
    fn disabled_items_report_their_reason() {
        let mut c = list();
        c.handle_key(key(KeyCode::Down));
        let ChecklistOutcome::Pending(Some(reason)) = c.handle_key(key(KeyCode::Char(' '))) else {
            panic!("expected a reason");
        };
        assert!(reason.contains("no Neon branch"), "{reason}");
        assert!(!c.checked(1));
        assert!(!c.checked(9));
    }

    #[test]
    fn enter_applies_and_esc_cancels() {
        let mut c = list();
        assert_eq!(c.handle_key(key(KeyCode::Enter)), ChecklistOutcome::Apply);
        assert_eq!(c.handle_key(key(KeyCode::Esc)), ChecklistOutcome::Cancel);
    }
}
