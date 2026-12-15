//! Column-aware table: layout, truncation, selection state and rendering.
//!
//! State ([`TableState`]) is independent from rendering ([`render_table`]):
//! every operation is testable without a terminal. Selection is keyed by row
//! id ([`TableRow::id`]), never by visible index, so filtering never changes
//! what is selected.

use std::cmp::Reverse;
use std::collections::BTreeSet;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::filter::filter_indices;
use super::theme::Theme;
use crate::output::sanitize;

/// Spaces between two columns (also between the marker and the first column).
pub const GUTTER: u16 = 2;
/// Width of the selection marker column (`[x]`, `[ ]`, ` · `).
pub const MARKER_WIDTH: u16 = 3;
/// Appended to truncated text.
pub const ELLIPSIS: char = '…';

/// Horizontal alignment of a column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    /// Text starts at the left edge (default).
    #[default]
    Left,
    /// Text ends at the right edge (numbers).
    Right,
}

/// Static description of one data column (the marker column is implicit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnSpec {
    /// Header text, also counted in the natural width.
    pub header: &'static str,
    /// Width the column may shrink to before being hidden.
    pub min: u16,
    /// Width the column never exceeds; `None` = content width.
    pub max: Option<u16>,
    /// Lower = hidden first when the terminal is too narrow.
    pub priority: u8,
    /// Alignment of header and cells.
    pub align: Align,
    /// Receives leftover width (up to `max`).
    pub grow: bool,
}

impl ColumnSpec {
    /// Left-aligned column, no max, priority 0, not growing.
    #[must_use]
    pub const fn new(header: &'static str, min: u16) -> Self {
        Self {
            header,
            min,
            max: None,
            priority: 0,
            align: Align::Left,
            grow: false,
        }
    }

    /// Sets the maximum width.
    #[must_use]
    pub const fn max(mut self, max: u16) -> Self {
        self.max = Some(max);
        self
    }

    /// Sets the priority (lower = hidden first).
    #[must_use]
    pub const fn priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }

    /// Right-aligns the column.
    #[must_use]
    pub const fn right(mut self) -> Self {
        self.align = Align::Right;
        self
    }

    /// Lets the column take leftover width.
    #[must_use]
    pub const fn grow(mut self) -> Self {
        self.grow = true;
        self
    }

    fn upper(&self) -> u16 {
        self.max.map_or(u16::MAX, |max| max.max(self.min))
    }

    fn clamp(&self, width: u16) -> u16 {
        width.clamp(self.min, self.upper())
    }

    /// Shrunk first: growing columns and columns without a max.
    fn elastic(&self) -> bool {
        self.grow || self.max.is_none()
    }
}

/// One table cell: text and caller-provided style (e.g. risk color).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cell {
    /// Displayed text; control characters are replaced at render time.
    pub text: String,
    /// Style patched over the row style; colors are stripped without color.
    pub style: Style,
}

impl Cell {
    /// Unstyled cell.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: Style::new(),
        }
    }

    /// Sets the style.
    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }
}

impl From<String> for Cell {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<&str> for Cell {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

/// A row the table can show and select.
pub trait TableRow {
    /// Stable unique id (e.g. the inventory index). Selection is keyed by it.
    fn id(&self) -> usize;
    /// One cell per [`ColumnSpec`], in order; missing cells render empty.
    fn cells(&self) -> Vec<Cell>;
    /// Text matched by the fuzzy filter.
    fn search_text(&self) -> String;
    /// `Err(reason)` when the row can never be selected.
    ///
    /// # Errors
    ///
    /// The reason is shown in the status line when the user tries anyway.
    fn selectable(&self) -> Result<(), String>;
}

/// Display width of `text` (Unicode, control characters count as zero).
#[must_use]
pub fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn width_u16(text: &str) -> u16 {
    u16::try_from(display_width(text)).unwrap_or(u16::MAX)
}

/// `text` cut to at most `width` display columns, ending with `…` when cut.
/// Wide characters that do not fit are dropped whole (the result may then be
/// one column narrower than `width`).
#[must_use]
pub fn truncate(text: &str, width: u16) -> String {
    let width = usize::from(width);
    if display_width(text) <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let budget = width - 1;
    let mut used = 0;
    let mut out = String::new();
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > budget {
            break;
        }
        used += w;
        out.push(c);
    }
    out.push(ELLIPSIS);
    out
}

/// `text` truncated then padded with spaces to exactly `width` columns
/// (except when a wide character could not fit).
#[must_use]
pub fn fit(text: &str, width: u16, align: Align) -> String {
    let cut = truncate(text, width);
    let pad = usize::from(width).saturating_sub(display_width(&cut));
    match align {
        Align::Left => format!("{cut}{}", " ".repeat(pad)),
        Align::Right => format!("{}{cut}", " ".repeat(pad)),
    }
}

/// Width of each column for `available` columns of screen, `None` = hidden.
///
/// 1. Natural width = widest cell or header, clamped to `[min, max]`.
/// 2. Too wide: shrink elastic columns (`grow` or no `max`) down to `min`,
///    lowest priority first (rightmost on ties), then the other columns the
///    same way. Low-priority columns are thus truncated before important ones.
/// 3. Still too wide: hide the lowest-priority column (rightmost on ties) and
///    start again from natural widths.
/// 4. Leftover width goes to `grow` columns, evenly, up to their `max`.
///
/// Visible columns are separated by [`GUTTER`]; `available` excludes the
/// marker column.
#[must_use]
pub fn layout_columns(
    specs: &[ColumnSpec],
    rows: &[Vec<Cell>],
    available: u16,
) -> Vec<Option<u16>> {
    let natural: Vec<u16> = specs
        .iter()
        .enumerate()
        .map(|(i, spec)| {
            let content = rows
                .iter()
                .filter_map(|row| row.get(i))
                .map(|cell| width_u16(&sanitize(&cell.text)))
                .max()
                .unwrap_or(0);
            spec.clamp(content.max(width_u16(spec.header)))
        })
        .collect();
    let available = u32::from(available);
    let mut shown: Vec<usize> = (0..specs.len()).collect();
    while !shown.is_empty() {
        let gutters = u32::from(GUTTER) * u32::try_from(shown.len() - 1).unwrap_or(u32::MAX);
        let min_total: u32 = shown.iter().map(|&i| u32::from(specs[i].min)).sum::<u32>() + gutters;
        if min_total <= available {
            let mut widths = natural.clone();
            let total: u32 = shown.iter().map(|&i| u32::from(widths[i])).sum::<u32>() + gutters;
            if total > available {
                let mut excess = total - available;
                let (elastic, rigid): (Vec<usize>, Vec<usize>) =
                    shown.iter().partition(|&&i| specs[i].elastic());
                excess = shrink(&mut widths, specs, &elastic, excess);
                shrink(&mut widths, specs, &rigid, excess);
            } else {
                grow(&mut widths, specs, &shown, available - total);
            }
            let mut out = vec![None; specs.len()];
            for &i in &shown {
                out[i] = Some(widths[i]);
            }
            return out;
        }
        if let Some(pos) = shown
            .iter()
            .enumerate()
            .min_by_key(|&(_, &i)| (specs[i].priority, Reverse(i)))
            .map(|(pos, _)| pos)
        {
            shown.remove(pos);
        }
    }
    vec![None; specs.len()]
}

/// Takes `excess` columns from `candidates`, each down to its `min`, lowest
/// priority first (rightmost on ties); returns what is left.
fn shrink(widths: &mut [u16], specs: &[ColumnSpec], candidates: &[usize], mut excess: u32) -> u32 {
    let mut order = candidates.to_vec();
    order.sort_by_key(|&i| (specs[i].priority, Reverse(i)));
    for i in order {
        let room = u32::from(widths[i].saturating_sub(specs[i].min));
        let take = room.min(excess);
        // `take <= room`, which fits in u16.
        widths[i] -= u16::try_from(take).unwrap_or(0);
        excess -= take;
    }
    excess
}

/// Spreads `leftover` over the growing columns among `shown`, up to their max.
fn grow(widths: &mut [u16], specs: &[ColumnSpec], shown: &[usize], mut leftover: u32) {
    let growing: Vec<usize> = shown.iter().copied().filter(|&i| specs[i].grow).collect();
    while leftover > 0 {
        let mut progressed = false;
        for &i in &growing {
            if leftover == 0 {
                break;
            }
            if widths[i] < specs[i].upper() {
                widths[i] += 1;
                leftover -= 1;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
}

/// Rows, filter, cursor and selection of a table.
#[derive(Debug, Clone)]
pub struct TableState<T> {
    rows: Vec<T>,
    search: Vec<String>,
    query: String,
    /// Indices into `rows`, in display order.
    visible: Vec<usize>,
    /// Index into `visible`.
    cursor: usize,
    /// First visible index drawn (scrolling).
    offset: usize,
    selected: BTreeSet<usize>,
    /// Data rows drawn at the last render, for page moves.
    page: usize,
}

impl<T: TableRow> TableState<T> {
    /// All rows visible in the given order, nothing selected.
    #[must_use]
    pub fn new(rows: Vec<T>) -> Self {
        let search = rows.iter().map(TableRow::search_text).collect();
        let visible = (0..rows.len()).collect();
        Self {
            rows,
            search,
            query: String::new(),
            visible,
            cursor: 0,
            offset: 0,
            selected: BTreeSet::new(),
            page: 10,
        }
    }

    /// Every row, in original order.
    #[must_use]
    pub fn rows(&self) -> &[T] {
        &self.rows
    }

    /// Rows passing the filter, in display order.
    pub fn visible_rows(&self) -> impl Iterator<Item = &T> {
        self.visible.iter().map(|&i| &self.rows[i])
    }

    /// Number of rows passing the filter.
    #[must_use]
    pub fn visible_len(&self) -> usize {
        self.visible.len()
    }

    /// Cursor position among visible rows.
    #[must_use]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Row under the cursor.
    #[must_use]
    pub fn current(&self) -> Option<&T> {
        self.visible.get(self.cursor).map(|&i| &self.rows[i])
    }

    /// Current filter query.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Replaces the filter query. The cursor stays on the same row when it is
    /// still visible, otherwise goes to the first row. Selection is kept.
    pub fn set_query(&mut self, query: impl Into<String>) {
        let current = self.current().map(TableRow::id);
        self.query = query.into();
        self.visible = filter_indices(&self.query, &self.search);
        self.offset = 0;
        self.cursor = current
            .and_then(|id| self.visible.iter().position(|&i| self.rows[i].id() == id))
            .unwrap_or(0);
    }

    /// Moves the cursor by `delta` visible rows, clamped.
    pub fn move_by(&mut self, delta: isize) {
        let last = self.visible.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
    }

    /// One row up.
    pub fn up(&mut self) {
        self.move_by(-1);
    }

    /// One row down.
    pub fn down(&mut self) {
        self.move_by(1);
    }

    /// One page up (page = data rows drawn at the last render).
    pub fn page_up(&mut self) {
        self.move_by(-isize::try_from(self.page.max(1)).unwrap_or(isize::MAX));
    }

    /// One page down.
    pub fn page_down(&mut self) {
        self.move_by(isize::try_from(self.page.max(1)).unwrap_or(isize::MAX));
    }

    /// First visible row.
    pub fn home(&mut self) {
        self.cursor = 0;
    }

    /// Last visible row.
    pub fn end(&mut self) {
        self.cursor = self.visible.len().saturating_sub(1);
    }

    /// Whether the row with this id is selected.
    #[must_use]
    pub fn is_selected(&self, id: usize) -> bool {
        self.selected.contains(&id)
    }

    /// Selected row ids (visible or not), ascending.
    #[must_use]
    pub fn selected_ids(&self) -> &BTreeSet<usize> {
        &self.selected
    }

    /// Selected rows (visible or not), in original order.
    #[must_use]
    pub fn selected_rows(&self) -> Vec<&T> {
        self.rows
            .iter()
            .filter(|row| self.selected.contains(&row.id()))
            .collect()
    }

    /// Selected rows hidden by the filter.
    #[must_use]
    pub fn hidden_selected(&self) -> usize {
        let visible: BTreeSet<usize> = self.visible_rows().map(TableRow::id).collect();
        self.selected
            .iter()
            .filter(|id| !visible.contains(id))
            .count()
    }

    /// Toggles the row under the cursor; returns its new state.
    ///
    /// # Errors
    ///
    /// The row's [`TableRow::selectable`] reason, or a message when the table
    /// is empty. Nothing changes.
    pub fn toggle_current(&mut self) -> Result<bool, String> {
        let row = self
            .current()
            .ok_or_else(|| "no row under the cursor".to_owned())?;
        row.selectable()?;
        let id = row.id();
        if self.selected.remove(&id) {
            Ok(false)
        } else {
            self.selected.insert(id);
            Ok(true)
        }
    }

    /// Selects every visible selectable row; returns how many were added.
    pub fn select_all_visible(&mut self) -> usize {
        self.select_visible_where(|_| true)
    }

    /// Selects every visible selectable row matching `predicate` (phase
    /// shortcuts such as "orphans"); returns how many were added.
    pub fn select_visible_where(&mut self, mut predicate: impl FnMut(&T) -> bool) -> usize {
        let ids: Vec<usize> = self
            .visible_rows()
            .filter(|row| row.selectable().is_ok() && predicate(row))
            .map(TableRow::id)
            .collect();
        ids.into_iter()
            .filter(|&id| self.selected.insert(id))
            .count()
    }

    /// Unselects every row, hidden ones included.
    pub fn clear_selection(&mut self) {
        self.selected.clear();
    }

    /// Keeps the cursor inside the `height` rows drawn from `offset`.
    fn scroll_to_cursor(&mut self, height: usize) {
        self.page = height;
        if height == 0 {
            return;
        }
        if self.cursor < self.offset {
            self.offset = self.cursor;
        } else if self.cursor >= self.offset + height {
            self.offset = self.cursor + 1 - height;
        }
        let max_offset = self.visible.len().saturating_sub(height);
        self.offset = self.offset.min(max_offset);
    }
}

/// Draws `state` into `area`: header line, then visible rows. The cursor row
/// is reversed when `focused`; unselectable rows are dim and marked `·`.
/// Column widths are computed over **all** rows so filtering does not make
/// columns jump.
pub fn render_table<T: TableRow>(
    area: Rect,
    buf: &mut Buffer,
    state: &mut TableState<T>,
    specs: &[ColumnSpec],
    theme: Theme,
    focused: bool,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let cells: Vec<Vec<Cell>> = state.rows.iter().map(TableRow::cells).collect();
    let data_width = area.width.saturating_sub(MARKER_WIDTH + GUTTER);
    let widths = layout_columns(specs, &cells, data_width);

    let header_cells: Vec<Cell> = specs.iter().map(|s| Cell::new(s.header)).collect();
    let header = build_line(
        " ".repeat(usize::from(MARKER_WIDTH)),
        &header_cells,
        specs,
        &widths,
        theme,
        area.width,
    )
    .style(theme.header());
    buf.set_line(area.x, area.y, &header, area.width);

    let height = usize::from(area.height - 1);
    state.scroll_to_cursor(height);
    if state.visible.is_empty() {
        let message = if state.rows.is_empty() {
            "No rows."
        } else {
            "No rows match the filter."
        };
        if area.height > 1 {
            let line = Line::styled(message, theme.dim());
            buf.set_line(area.x, area.y + 1, &line, area.width);
        }
        return;
    }
    for (line_no, pos) in (state.offset..state.visible.len()).take(height).enumerate() {
        let index = state.visible[pos];
        let row = &state.rows[index];
        let selectable = row.selectable().is_ok();
        let marker = if !selectable {
            " · "
        } else if state.selected.contains(&row.id()) {
            "[x]"
        } else {
            "[ ]"
        };
        let mut style = Style::new();
        if !selectable {
            style = style.patch(theme.dim());
        }
        if focused && pos == state.cursor {
            style = style.patch(theme.cursor());
        }
        let line = build_line(
            marker.to_owned(),
            &cells[index],
            specs,
            &widths,
            theme,
            area.width,
        )
        .style(style);
        let y = area.y + 1 + u16::try_from(line_no).unwrap_or(u16::MAX);
        buf.set_line(area.x, y, &line, area.width);
    }
}

/// Marker, then each shown column fitted to its width, then padding to `total`
/// so a line style (reversed cursor) covers the whole row.
fn build_line(
    marker: String,
    cells: &[Cell],
    specs: &[ColumnSpec],
    widths: &[Option<u16>],
    theme: Theme,
    total: u16,
) -> Line<'static> {
    let gutter = " ".repeat(usize::from(GUTTER));
    let mut used = display_width(&marker);
    let mut spans = vec![Span::raw(marker)];
    for (i, spec) in specs.iter().enumerate() {
        let Some(width) = widths.get(i).copied().flatten() else {
            continue;
        };
        let (text, style) = cells.get(i).map_or((String::new(), Style::new()), |c| {
            (sanitize(&c.text), c.style)
        });
        let text = fit(&text, width, spec.align);
        used += display_width(&gutter) + display_width(&text);
        spans.push(Span::raw(gutter.clone()));
        spans.push(Span::styled(text, theme.style(style)));
    }
    let pad = usize::from(total).saturating_sub(used);
    if pad > 0 {
        spans.push(Span::raw(" ".repeat(pad)));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(texts: &[&[&str]]) -> Vec<Vec<Cell>> {
        texts
            .iter()
            .map(|row| row.iter().map(|t| Cell::new(*t)).collect())
            .collect()
    }

    #[test]
    fn natural_widths_when_everything_fits() {
        let specs = [ColumnSpec::new("A", 1), ColumnSpec::new("BB", 1)];
        let data = rows(&[&["hello", "x"], &["hi", "yyy"]]);
        // 5 + 2 + 3 = 10
        assert_eq!(layout_columns(&specs, &data, 10), vec![Some(5), Some(3)]);
        assert_eq!(layout_columns(&specs, &data, 50), vec![Some(5), Some(3)]);
    }

    #[test]
    fn header_wider_than_content_sets_the_width() {
        let specs = [ColumnSpec::new("AHEAD/BEHIND", 3), ColumnSpec::new("X", 1)];
        let data = rows(&[&["+1/-2", "a"]]);
        assert_eq!(layout_columns(&specs, &data, 80), vec![Some(12), Some(1)]);
    }

    #[test]
    fn natural_width_is_clamped_to_min_and_max() {
        let specs = [ColumnSpec::new("A", 6), ColumnSpec::new("B", 1).max(4)];
        let data = rows(&[&["ab", "abcdefgh"]]);
        assert_eq!(layout_columns(&specs, &data, 80), vec![Some(6), Some(4)]);
    }

    #[test]
    fn shrinks_elastic_columns_first_lowest_priority_first() {
        let specs = [
            ColumnSpec::new("BRANCH", 6).priority(9),
            ColumnSpec::new("STATE", 5).max(10).priority(0),
            ColumnSpec::new("PATH", 4).grow().priority(1),
        ];
        let data = rows(&[&["a-long-branch-name-xx", "merged", "/some/long/path/here"]]);
        // Natural: 21 + 6 + 20 + 4 gutters = 51. Available 41: the elastic
        // column with the lowest priority (PATH) loses 10.
        assert_eq!(
            layout_columns(&specs, &data, 41),
            vec![Some(21), Some(6), Some(10)]
        );
        // 31: PATH down to its min (4), then BRANCH loses the rest.
        assert_eq!(
            layout_columns(&specs, &data, 31),
            vec![Some(17), Some(6), Some(4)]
        );
        // Elastic columns at their mins (6 and 4), then the rigid one shrinks.
        assert_eq!(
            layout_columns(&specs, &data, 19),
            vec![Some(6), Some(5), Some(4)]
        );
        // Ties: the rightmost column shrinks first.
        let tied = [ColumnSpec::new("A", 1), ColumnSpec::new("B", 1)];
        let data = rows(&[&["aaaa", "bbbb"]]);
        assert_eq!(layout_columns(&tied, &data, 7), vec![Some(4), Some(1)]);
    }

    #[test]
    fn hides_lowest_priority_columns_when_mins_do_not_fit() {
        let specs = [
            ColumnSpec::new("BRANCH", 10).priority(9),
            ColumnSpec::new("PR", 4).priority(5),
            ColumnSpec::new("PATH", 10).priority(1).grow(),
        ];
        let data = rows(&[&["feature/x", "#12", "/p"]]);
        // Mins: 10 + 4 + 10 + 4 = 28 > 20 → PATH hidden; BRANCH, PR natural.
        assert_eq!(
            layout_columns(&specs, &data, 20),
            vec![Some(10), Some(4), None]
        );
        // 13: PR hidden next.
        assert_eq!(
            layout_columns(&specs, &data, 13),
            vec![Some(10), None, None]
        );
        // Ties: the rightmost column goes first.
        let tied = [ColumnSpec::new("A", 5), ColumnSpec::new("B", 5)];
        assert_eq!(layout_columns(&tied, &[], 6), vec![Some(5), None]);
    }

    #[test]
    fn leftover_goes_to_growing_columns_up_to_max() {
        let specs = [
            ColumnSpec::new("A", 1),
            ColumnSpec::new("B", 1).grow(),
            ColumnSpec::new("C", 1).grow().max(3),
        ];
        let data = rows(&[&["a", "b", "c"]]);
        // Natural 1+1+1+4 = 7; 13 leaves 6: C capped at 3 (+2), B gets 4.
        assert_eq!(
            layout_columns(&specs, &data, 13),
            vec![Some(1), Some(5), Some(3)]
        );
    }

    #[test]
    fn zero_width_hides_everything() {
        let specs = [ColumnSpec::new("A", 1)];
        assert_eq!(layout_columns(&specs, &rows(&[&["x"]]), 0), vec![None]);
        let zero_min = [ColumnSpec::new("", 0)];
        assert_eq!(layout_columns(&zero_min, &[], 0), vec![Some(0)]);
        assert_eq!(layout_columns(&[], &[], 10), Vec::<Option<u16>>::new());
    }

    #[test]
    fn widths_use_display_width() {
        let specs = [ColumnSpec::new("N", 1), ColumnSpec::new("E", 1)];
        let data = rows(&[&["日本語", "🚀ok"]]);
        assert_eq!(layout_columns(&specs, &data, 80), vec![Some(6), Some(4)]);
    }

    #[test]
    fn truncates_by_display_width_with_an_ellipsis() {
        assert_eq!(truncate("hello", 5), "hello");
        assert_eq!(truncate("hello world", 5), "hell…");
        assert_eq!(truncate("hello", 1), "…");
        assert_eq!(truncate("hello", 0), "");
        // 日 is two columns: "日本" (4) + "…" = 5.
        assert_eq!(truncate("日本語です", 5), "日本…");
        // A wide character that does not fit is dropped whole.
        assert_eq!(truncate("日本語です", 4), "日…");
        assert_eq!(display_width(&truncate("日本語です", 4)), 3);
        assert_eq!(truncate("🚀🚀🚀", 4), "🚀…");
    }

    #[test]
    fn fit_pads_and_aligns() {
        assert_eq!(fit("ab", 4, Align::Left), "ab  ");
        assert_eq!(fit("ab", 4, Align::Right), "  ab");
        assert_eq!(fit("abcdef", 4, Align::Right), "abc…");
        assert_eq!(fit("日本語", 5, Align::Left), "日本…");
    }

    #[derive(Debug, Clone)]
    struct Row {
        id: usize,
        name: &'static str,
        locked: bool,
    }

    impl TableRow for Row {
        fn id(&self) -> usize {
            self.id
        }
        fn cells(&self) -> Vec<Cell> {
            vec![Cell::new(self.name)]
        }
        fn search_text(&self) -> String {
            self.name.to_owned()
        }
        fn selectable(&self) -> Result<(), String> {
            if self.locked {
                Err(format!("{}: primary checkout", self.name))
            } else {
                Ok(())
            }
        }
    }

    fn state() -> TableState<Row> {
        let names = [
            "main",
            "feature/login",
            "fix/logout",
            "feature/billing",
            "chore/deps",
        ];
        TableState::new(
            names
                .iter()
                .enumerate()
                // Ids deliberately differ from indices.
                .map(|(i, name)| Row {
                    id: 100 + i,
                    name,
                    locked: i == 0,
                })
                .collect(),
        )
    }

    #[test]
    fn selection_is_keyed_by_id_and_survives_filtering() {
        let mut s = state();
        s.down(); // feature/login (101)
        assert_eq!(s.toggle_current(), Ok(true));
        s.set_query("log");
        // login and logout remain; cursor stays on login.
        let names: Vec<_> = s.visible_rows().map(|r| r.name).collect();
        assert_eq!(names, ["feature/login", "fix/logout"]);
        assert_eq!(s.current().map(|r| r.id), Some(101));
        s.down();
        assert_eq!(s.toggle_current(), Ok(true)); // logout (102)
        s.set_query("billing");
        assert_eq!(s.cursor(), 0);
        assert_eq!(s.hidden_selected(), 2);
        s.set_query("");
        assert_eq!(
            s.selected_ids().iter().copied().collect::<Vec<_>>(),
            [101, 102]
        );
        let selected: Vec<_> = s.selected_rows().iter().map(|r| r.name).collect();
        assert_eq!(selected, ["feature/login", "fix/logout"]);
    }

    #[test]
    fn unselectable_rows_cannot_be_toggled() {
        let mut s = state();
        let err = s.toggle_current().unwrap_err();
        assert!(err.contains("primary checkout"), "{err}");
        assert!(s.selected_ids().is_empty());
    }

    #[test]
    fn select_all_visible_skips_unselectable_and_hidden_rows() {
        let mut s = state();
        s.set_query("feature");
        assert_eq!(s.select_all_visible(), 2);
        assert_eq!(s.select_all_visible(), 0);
        s.set_query("");
        assert_eq!(s.select_all_visible(), 2); // fix, chore; main skipped
        assert_eq!(s.selected_ids().len(), 4);
        assert!(!s.is_selected(100));
        s.clear_selection();
        assert!(s.selected_ids().is_empty());
    }

    #[test]
    fn select_visible_where_uses_the_predicate() {
        let mut s = state();
        assert_eq!(s.select_visible_where(|r| r.name.starts_with("fix")), 1);
        assert!(s.is_selected(102));
        // main matches but is unselectable.
        assert_eq!(s.select_visible_where(|r| r.name == "main"), 0);
    }

    #[test]
    fn cursor_moves_are_clamped() {
        let mut s = state();
        s.up();
        assert_eq!(s.cursor(), 0);
        s.end();
        assert_eq!(s.cursor(), 4);
        s.down();
        assert_eq!(s.cursor(), 4);
        s.page = 3;
        s.page_up();
        assert_eq!(s.cursor(), 1);
        s.page_down();
        assert_eq!(s.cursor(), 4);
        s.home();
        assert_eq!(s.cursor(), 0);
        s.set_query("zzz");
        s.down();
        assert_eq!(s.cursor(), 0);
        assert!(s.current().is_none());
        assert!(s.toggle_current().is_err());
    }

    #[test]
    fn scrolling_follows_the_cursor() {
        let mut s = state();
        s.end();
        s.scroll_to_cursor(2);
        assert_eq!(s.offset, 3);
        s.home();
        s.scroll_to_cursor(2);
        assert_eq!(s.offset, 0);
    }
}
