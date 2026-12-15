//! Scrollable detail pane showing caller-built lines for the current row.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph, Widget, Wrap};

use super::theme::Theme;

/// Terminal width from which the detail pane sits right of the table;
/// narrower terminals put it below.
pub const SIDE_BY_SIDE_MIN_WIDTH: u16 = 140;

/// Scroll position of the detail pane. Reset it when the row changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DetailState {
    scroll: u16,
}

impl DetailState {
    /// First line shown.
    #[must_use]
    pub fn scroll(self) -> u16 {
        self.scroll
    }

    /// Scrolls down by `n` lines, at most to the last of `line_count` lines.
    pub fn scroll_down(&mut self, n: u16, line_count: usize) {
        let last = u16::try_from(line_count.saturating_sub(1)).unwrap_or(u16::MAX);
        self.scroll = self.scroll.saturating_add(n).min(last);
    }

    /// Scrolls up by `n` lines.
    pub fn scroll_up(&mut self, n: u16) {
        self.scroll = self.scroll.saturating_sub(n);
    }

    /// Back to the first line.
    pub fn reset(&mut self) {
        self.scroll = 0;
    }
}

/// Draws `lines` in a bordered, wrapping pane titled `title` (lines are
/// sanitized and follow the color policy, see [`Theme::lines`]).
pub fn render_detail(
    area: Rect,
    buf: &mut Buffer,
    title: &str,
    lines: &[Line<'static>],
    state: DetailState,
    theme: Theme,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(Line::styled(format!(" {title} "), theme.header()));
    Paragraph::new(theme.lines(lines))
        .block(block)
        .wrap(Wrap { trim: false })
        .scroll((state.scroll, 0))
        .render(area, buf);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_is_clamped() {
        let mut state = DetailState::default();
        state.scroll_up(3);
        assert_eq!(state.scroll(), 0);
        state.scroll_down(10, 4);
        assert_eq!(state.scroll(), 3);
        state.scroll_down(1, 0);
        assert_eq!(state.scroll(), 0);
        state.scroll_down(2, 10);
        state.reset();
        assert_eq!(state.scroll(), 0);
    }
}
