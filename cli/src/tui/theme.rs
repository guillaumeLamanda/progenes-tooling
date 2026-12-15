//! Neutral theme shared by every component.
//!
//! Components only use modifiers (bold, reversed, dim) plus a red accent for
//! errors. Colors carried by caller-provided cell styles (risk severity) go
//! through [`Theme::style`], which strips them when color is disabled.

use std::ffi::OsStr;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;

use crate::output::sanitize;

/// Color policy of the TUI. Modifiers are kept without color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    color: bool,
}

impl Default for Theme {
    fn default() -> Self {
        Self::new(true)
    }
}

impl Theme {
    /// `color = false` strips every foreground, background and underline color.
    #[must_use]
    pub const fn new(color: bool) -> Self {
        Self { color }
    }

    /// Whether colors are rendered.
    #[must_use]
    pub const fn color(self) -> bool {
        self.color
    }

    /// <https://no-color.org>: `NO_COLOR` present and non-empty disables color.
    /// The caller reads the variable (`std::env::var_os("NO_COLOR")`).
    #[must_use]
    pub fn no_color_requested(value: Option<&OsStr>) -> bool {
        value.is_some_and(|v| !v.is_empty())
    }

    /// `style`, without its colors when color is disabled.
    #[must_use]
    pub fn style(self, style: Style) -> Style {
        if self.color {
            style
        } else {
            Style {
                fg: None,
                bg: None,
                underline_color: None,
                ..style
            }
        }
    }

    /// Caller-built `lines` ready to draw: control characters replaced by `?`
    /// ([`sanitize`]) and colors stripped when color is disabled.
    #[must_use]
    pub fn lines(self, lines: &[Line<'static>]) -> Vec<Line<'static>> {
        lines
            .iter()
            .map(|line| {
                let mut line = line.clone();
                for span in &mut line.spans {
                    span.content = sanitize(&span.content).into();
                    span.style = self.style(span.style);
                }
                line.style = self.style(line.style);
                line
            })
            .collect()
    }

    /// Column headers and titles.
    #[must_use]
    pub fn header(self) -> Style {
        Style::new().add_modifier(Modifier::BOLD)
    }

    /// Row under the cursor, focused list item.
    #[must_use]
    pub fn cursor(self) -> Style {
        Style::new().add_modifier(Modifier::REVERSED)
    }

    /// Unselectable rows, disabled items, secondary text.
    #[must_use]
    pub fn dim(self) -> Style {
        Style::new().add_modifier(Modifier::DIM)
    }

    /// Key names in the help bar.
    #[must_use]
    pub fn key(self) -> Style {
        Style::new().add_modifier(Modifier::BOLD)
    }

    /// Errors and mismatching input.
    #[must_use]
    pub fn error(self) -> Style {
        self.style(Style::new().fg(Color::Red).add_modifier(Modifier::BOLD))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_color_requires_a_non_empty_value() {
        assert!(!Theme::no_color_requested(None));
        assert!(!Theme::no_color_requested(Some(OsStr::new(""))));
        assert!(Theme::no_color_requested(Some(OsStr::new("1"))));
    }

    #[test]
    fn colorless_theme_keeps_modifiers_only() {
        let style = Style::new()
            .fg(Color::Red)
            .bg(Color::Blue)
            .add_modifier(Modifier::BOLD);
        assert_eq!(Theme::new(true).style(style), style);
        assert_eq!(
            Theme::new(false).style(style),
            Style::new().add_modifier(Modifier::BOLD)
        );
    }

    #[test]
    fn lines_are_sanitized_and_follow_the_color_policy() {
        let lines = [Line::styled("a\tb\u{1b}[31m", Style::new().fg(Color::Red))];
        let out = Theme::new(false).lines(&lines);
        assert_eq!(out[0].spans[0].content, "a?b?[31m");
        assert_eq!(out[0].style, Style::new());
        assert_eq!(Theme::new(true).lines(&lines)[0].style.fg, Some(Color::Red));
    }
}
