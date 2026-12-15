//! Modal confirmation dialog: `y/N` or typing an exact phrase.

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget, Wrap};

use super::popup_area;
use super::theme::Theme;
use crate::model::risk::Confirmation;

/// What the user must do to confirm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmKind {
    /// `y`/`Y` confirms; any other key except scrolling cancels.
    YesNo,
    /// Type this exact phrase then Enter; Esc cancels.
    Phrase(String),
}

impl ConfirmKind {
    /// Dialog for a plan's [`Confirmation`]; `None` when nothing needs
    /// confirming ([`Confirmation::None`]).
    #[must_use]
    pub fn from_confirmation(confirmation: Confirmation) -> Option<Self> {
        match confirmation {
            Confirmation::None => None,
            Confirmation::Yes => Some(Self::YesNo),
            Confirmation::Phrase(phrase) => Some(Self::Phrase(phrase.to_owned())),
        }
    }
}

/// Result of a key in a [`ConfirmDialog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmOutcome {
    /// Still open.
    Pending,
    /// The user confirmed.
    Confirmed,
    /// The user cancelled.
    Cancelled,
}

/// A centered modal with a caller-provided body (the plan review) and a
/// confirmation prompt.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfirmDialog {
    title: String,
    body: Vec<Line<'static>>,
    kind: ConfirmKind,
    input: String,
    mismatch: bool,
    scroll: u16,
}

impl ConfirmDialog {
    /// New dialog, empty input, body scrolled to the top.
    #[must_use]
    pub fn new(title: impl Into<String>, body: Vec<Line<'static>>, kind: ConfirmKind) -> Self {
        Self {
            title: title.into(),
            body,
            kind,
            input: String::new(),
            mismatch: false,
            scroll: 0,
        }
    }

    /// Confirmation required.
    #[must_use]
    pub fn kind(&self) -> &ConfirmKind {
        &self.kind
    }

    /// Text typed so far (phrase mode).
    #[must_use]
    pub fn input(&self) -> &str {
        &self.input
    }

    /// ↑/↓/PgUp/PgDn scroll the body in both modes.
    ///
    /// - `YesNo`: `y`/`Y` confirm, any other key cancels.
    /// - `Phrase`: printable characters are typed, Backspace erases, Ctrl-U
    ///   clears, Enter confirms only when the input equals the phrase exactly
    ///   (otherwise flags a mismatch), Esc cancels.
    pub fn handle_key(&mut self, key: KeyEvent) -> ConfirmOutcome {
        match key.code {
            KeyCode::Up => {
                self.scroll = self.scroll.saturating_sub(1);
                return ConfirmOutcome::Pending;
            }
            KeyCode::Down => {
                self.scroll_down(1);
                return ConfirmOutcome::Pending;
            }
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(10);
                return ConfirmOutcome::Pending;
            }
            KeyCode::PageDown => {
                self.scroll_down(10);
                return ConfirmOutcome::Pending;
            }
            _ => {}
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match &self.kind {
            ConfirmKind::YesNo => match key.code {
                KeyCode::Char('y' | 'Y') if !ctrl && !alt => ConfirmOutcome::Confirmed,
                _ => ConfirmOutcome::Cancelled,
            },
            ConfirmKind::Phrase(phrase) => match key.code {
                KeyCode::Esc => ConfirmOutcome::Cancelled,
                KeyCode::Enter if self.input == *phrase => ConfirmOutcome::Confirmed,
                KeyCode::Enter => {
                    self.mismatch = true;
                    ConfirmOutcome::Pending
                }
                KeyCode::Backspace => {
                    self.input.pop();
                    self.mismatch = false;
                    ConfirmOutcome::Pending
                }
                KeyCode::Char('u') if ctrl => {
                    self.input.clear();
                    self.mismatch = false;
                    ConfirmOutcome::Pending
                }
                KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                    self.input.push(c);
                    self.mismatch = false;
                    ConfirmOutcome::Pending
                }
                _ => ConfirmOutcome::Pending,
            },
        }
    }

    fn scroll_down(&mut self, n: u16) {
        let last = u16::try_from(self.body.len().saturating_sub(1)).unwrap_or(u16::MAX);
        self.scroll = self.scroll.saturating_add(n).min(last);
    }

    /// Prompt lines under the body.
    fn footer(&self, theme: Theme) -> Vec<Line<'static>> {
        match &self.kind {
            ConfirmKind::YesNo => vec![
                Line::from(vec![
                    Span::raw("Proceed? "),
                    Span::styled("[y/N]", theme.key()),
                ]),
                Line::styled("y confirm · any other key cancels · ↑↓ scroll", theme.dim()),
            ],
            ConfirmKind::Phrase(phrase) => {
                let typed_style = if phrase.starts_with(&self.input) {
                    theme.key()
                } else {
                    theme.error()
                };
                let hint = if self.mismatch {
                    Line::styled(format!("Does not match \"{phrase}\"."), theme.error())
                } else {
                    Line::styled("Enter confirm · Esc cancel · ↑↓ scroll", theme.dim())
                };
                vec![
                    Line::from(vec![
                        Span::raw("Type "),
                        Span::styled(format!("\"{phrase}\""), theme.key()),
                        Span::raw(" to confirm:"),
                    ]),
                    Line::from(vec![
                        Span::raw("> "),
                        Span::styled(self.input.clone(), typed_style),
                        Span::raw("▏"),
                    ]),
                    hint,
                ]
            }
        }
    }

    /// Draws the dialog centered over `area`. The body wraps and scrolls; the
    /// prompt always stays visible at the bottom.
    pub fn render(&self, area: Rect, buf: &mut Buffer, theme: Theme) {
        let body = theme.lines(&self.body);
        let footer = theme.lines(&self.footer(theme));
        let content_width = body
            .iter()
            .chain(&footer)
            .map(Line::width)
            .max()
            .unwrap_or(0)
            .max(self.title.len() + 2);
        let width = (content_width + 4).clamp(40, 100);
        let height = body.len() + footer.len() + 3;
        let popup = popup_area(area, width, height);
        Clear.render(popup, buf);
        let block = Block::default()
            .borders(Borders::ALL)
            .title(Line::styled(format!(" {} ", self.title), theme.header()));
        let inner = block.inner(popup);
        block.render(popup, buf);
        let footer_height = u16::try_from(footer.len())
            .unwrap_or(u16::MAX)
            .min(inner.height);
        let body_area = Rect {
            height: inner.height.saturating_sub(footer_height + 1),
            ..inner
        };
        let footer_area = Rect {
            y: inner.y + inner.height - footer_height,
            height: footer_height,
            ..inner
        };
        Paragraph::new(body)
            .wrap(Wrap { trim: false })
            .scroll((self.scroll, 0))
            .render(body_area, buf);
        Paragraph::new(footer).render(footer_area, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(dialog: &mut ConfirmDialog, text: &str) {
        for c in text.chars() {
            assert_eq!(
                dialog.handle_key(key(KeyCode::Char(c))),
                ConfirmOutcome::Pending
            );
        }
    }

    #[test]
    fn maps_plan_confirmations() {
        assert_eq!(ConfirmKind::from_confirmation(Confirmation::None), None);
        assert_eq!(
            ConfirmKind::from_confirmation(Confirmation::Yes),
            Some(ConfirmKind::YesNo)
        );
        assert_eq!(
            ConfirmKind::from_confirmation(Confirmation::Phrase("remove locked")),
            Some(ConfirmKind::Phrase("remove locked".to_owned()))
        );
    }

    #[test]
    fn yes_no_confirms_only_on_y() {
        for c in ['y', 'Y'] {
            let mut d = ConfirmDialog::new("t", vec![], ConfirmKind::YesNo);
            assert_eq!(
                d.handle_key(key(KeyCode::Char(c))),
                ConfirmOutcome::Confirmed
            );
        }
        for code in [
            KeyCode::Char('n'),
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Char('x'),
        ] {
            let mut d = ConfirmDialog::new("t", vec![], ConfirmKind::YesNo);
            assert_eq!(
                d.handle_key(key(code)),
                ConfirmOutcome::Cancelled,
                "{code:?}"
            );
        }
        let mut d = ConfirmDialog::new(
            "t",
            vec![Line::raw("a"), Line::raw("b")],
            ConfirmKind::YesNo,
        );
        assert_eq!(d.handle_key(key(KeyCode::Down)), ConfirmOutcome::Pending);
        assert_eq!(d.scroll, 1);
        assert_eq!(
            d.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            ConfirmOutcome::Cancelled
        );
    }

    #[test]
    fn phrase_confirms_only_on_exact_match() {
        let mut d =
            ConfirmDialog::new("t", vec![], ConfirmKind::Phrase("remove locked".to_owned()));
        typed(&mut d, "remove lock");
        assert_eq!(d.handle_key(key(KeyCode::Enter)), ConfirmOutcome::Pending);
        assert!(d.mismatch);
        typed(&mut d, "ed ");
        assert_eq!(d.handle_key(key(KeyCode::Enter)), ConfirmOutcome::Pending);
        d.handle_key(key(KeyCode::Backspace));
        assert_eq!(d.input(), "remove locked");
        assert!(!d.mismatch);
        assert_eq!(d.handle_key(key(KeyCode::Enter)), ConfirmOutcome::Confirmed);
    }

    #[test]
    fn phrase_is_case_sensitive_and_y_is_just_a_letter() {
        let mut d = ConfirmDialog::new(
            "t",
            vec![],
            ConfirmKind::Phrase("remove current".to_owned()),
        );
        typed(&mut d, "y");
        assert_eq!(d.input(), "y");
        d.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(d.input(), "");
        typed(&mut d, "Remove current");
        assert_eq!(d.handle_key(key(KeyCode::Enter)), ConfirmOutcome::Pending);
        assert_eq!(d.handle_key(key(KeyCode::Esc)), ConfirmOutcome::Cancelled);
    }
}
