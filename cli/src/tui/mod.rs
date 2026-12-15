//! Generic full-screen TUI components (ratatui + crossterm).
//!
//! Every component keeps its state apart from rendering and handles keys as
//! a pure state transition, so behaviour and layout are tested without a
//! terminal ([`ratatui::backend::TestBackend`] + `insta` snapshots).
//!
//! - [`table`]: column layout, truncation, [`table::TableState`] (filter,
//!   cursor, selection by row id) and [`table::render_table`].
//! - [`filter`]: fuzzy matching (`nucleo-matcher`).
//! - [`detail`]: scrollable detail pane.
//! - [`checklist`]: per-row checkable options.
//! - [`keymap`]: layout-aware navigation keys (qwerty / bépo) and detection.
//! - [`confirm`]: `y/N` or typed-phrase confirmation dialog.
//! - [`app`]: [`app::App`] state machine and the [`app::Screen`] trait a
//!   command implements; keys return an [`app::Effect`] to the caller.
//! - [`terminal`]: TTY check, raw mode / alternate screen guard, event loop.
//! - [`theme`]: neutral styles and the `NO_COLOR` policy.

pub mod app;
pub mod checklist;
pub mod confirm;
pub mod detail;
pub mod filter;
pub mod keymap;
pub mod table;
pub mod terminal;
pub mod theme;

#[cfg(test)]
mod tests;

use ratatui::layout::Rect;

/// A `width` × `height` rectangle centered in `area`, shrunk to leave a
/// one-cell margin when `area` is too small.
#[must_use]
pub fn popup_area(area: Rect, width: usize, height: usize) -> Rect {
    let max_w = area.width.saturating_sub(2).max(1).min(area.width);
    let max_h = area.height.saturating_sub(2).max(1).min(area.height);
    let width = u16::try_from(width).unwrap_or(u16::MAX).min(max_w);
    let height = u16::try_from(height).unwrap_or(u16::MAX).min(max_h);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}
