//! Application state machine shared by interactive commands.
//!
//! A command implements [`Screen`] (columns, detail, options, plan review,
//! extra shortcuts) and drives an [`App`]:
//!
//! ```text
//! Browse ──/──▶ Filter ──Enter/Esc──▶ Browse
//!   │ o ──▶ Options ──Enter (apply) / Esc (discard)──▶ Browse
//!   │ ? ──▶ Help ──any key──▶ Browse
//!   │ Enter ──▶ Confirm ──cancel──▶ Browse
//!   │                    └─confirm──▶ Running ──finish()──▶ Done ──any key but ↑↓/nav──▶ Effect::Quit
//!   └ q / Esc (empty filter) / Ctrl-C anywhere ──▶ Effect::Quit
//! ```
//!
//! Navigation letters depend on the [`Keymap`] (`j`/`k` everywhere, plus
//! `s`/`r` in bépo); they apply in Browse, Options and Done, never in the
//! text-input modes (Filter, typed-phrase confirmation).
//!
//! [`App::handle_key`] only changes state and returns an [`Effect`]; it never
//! runs anything. On [`Effect::Confirmed`] the caller executes its plan,
//! reporting progress with [`App::push_log`] and redrawing, then calls
//! [`App::finish`].

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget};

use super::checklist::{Checklist, ChecklistOutcome};
use super::confirm::{ConfirmDialog, ConfirmKind, ConfirmOutcome};
use super::detail::{DetailState, SIDE_BY_SIDE_MIN_WIDTH, render_detail};
use super::keymap::{Keymap, Nav, OVERRIDE_VAR};
use super::popup_area;
use super::table::{ColumnSpec, TableRow, TableState, render_table};
use super::theme::Theme;

/// Plan review shown before confirmation.
#[derive(Debug, Clone, PartialEq)]
pub struct Review {
    /// Dialog title (e.g. "Remove 3 worktrees").
    pub title: String,
    /// Every item, its actions, risks and skipped reasons.
    pub body: Vec<Line<'static>>,
    /// Required confirmation (see [`ConfirmKind::from_confirmation`]).
    pub confirm: ConfirmKind,
}

/// Answer of [`Screen::on_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScreenKey {
    /// Not a screen shortcut: the default key map applies.
    Ignored,
    /// Consumed.
    Handled,
    /// Consumed, with a status message.
    Status(String),
}

/// What a command plugs into [`App`].
pub trait Screen {
    /// Table row type.
    type Row: TableRow;

    /// Title bar text (command name, repository…).
    fn title(&self) -> String;

    /// Table columns, matching [`TableRow::cells`].
    fn columns(&self) -> &[ColumnSpec];

    /// Detail pane lines for `row`.
    fn detail(&self, row: &Self::Row) -> Vec<Line<'static>>;

    /// Options of `row` (`o`), as an editable copy; `None` = no options.
    fn options(&self, _row: &Self::Row) -> Option<Checklist> {
        None
    }

    /// Stores options edited with `o` then applied with Enter.
    fn apply_options(&mut self, _row_id: usize, _options: &Checklist) {}

    /// Builds the review of the selected rows (Enter).
    ///
    /// # Errors
    ///
    /// A status message when there is nothing to confirm.
    fn review(&mut self, selected: &[&Self::Row]) -> Result<Review, String>;

    /// Screen-specific shortcuts in browse mode, consulted **before** the
    /// default key map (Ctrl-C excepted), e.g. `o` "select orphans" when the
    /// screen has no row options.
    fn on_key(&mut self, _key: KeyEvent, _table: &mut TableState<Self::Row>) -> ScreenKey {
        ScreenKey::Ignored
    }

    /// Extra `(key, description)` pairs for the help bar and `?` popup.
    fn help(&self) -> Vec<(&'static str, &'static str)> {
        Vec::new()
    }
}

/// Current interaction mode.
#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    /// Moving and selecting in the table.
    Browse,
    /// Typing the filter query.
    Filter,
    /// Editing the options of one row.
    Options {
        /// Row being edited.
        row_id: usize,
        /// Edited copy, applied on Enter.
        checklist: Checklist,
    },
    /// `?` popup.
    Help,
    /// Plan review and confirmation.
    Confirm(ConfirmDialog),
    /// The caller is executing; keys are ignored (Ctrl-C excepted).
    Running,
    /// Execution finished; ↑↓ and the move keys scroll the log, any other
    /// key quits.
    Done,
}

/// What the caller must do after a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Nothing: redraw and read the next key.
    Continue,
    /// Leave the TUI without running anything (or after `Done`).
    Quit,
    /// The user confirmed the review of these row ids (ascending). The app is
    /// now in [`Mode::Running`].
    Confirmed(Vec<usize>),
}

/// Full key map of `keymap`, shown by `?`.
#[must_use]
pub fn browse_keys(keymap: Keymap) -> Vec<(&'static str, &'static str)> {
    let (moves, scroll) = match keymap {
        Keymap::Qwerty => ("↑↓ j k", "J K"),
        Keymap::Bepo => ("↑↓ s r (j k)", "S R (J K)"),
    };
    let mut keys = vec![(moves, "move")];
    keys.extend(BROWSE_KEYS_REST.iter().copied());
    keys.insert(9, (scroll, "scroll details"));
    keys
}

const BROWSE_KEYS_REST: [(&str, &str); 11] = [
    ("PgUp PgDn", "page"),
    ("g G", "first / last row"),
    ("Space Tab", "select / unselect row"),
    ("a", "select all visible rows"),
    ("n", "clear the selection"),
    ("/", "filter (Esc leaves, Esc again clears)"),
    ("o", "options of the row"),
    ("d", "show / hide details"),
    ("Enter", "review and confirm"),
    ("?", "help"),
    ("q Esc", "quit (Ctrl-C always quits)"),
];

/// Generic interactive table application around a [`Screen`].
pub struct App<S: Screen> {
    /// Command-specific part.
    pub screen: S,
    /// Rows, filter, cursor, selection.
    pub table: TableState<S::Row>,
    mode: Mode,
    status: Option<String>,
    theme: Theme,
    keymap: Keymap,
    show_detail: bool,
    detail: DetailState,
    detail_row: Option<usize>,
    log_title: String,
    log: Vec<Line<'static>>,
    log_scroll: usize,
    /// Show the log from its first line (a status table) rather than its
    /// last ones (a scrolling log).
    log_top: bool,
}

impl<S: Screen> App<S> {
    /// Browse mode, all rows visible, details shown.
    pub fn new(screen: S, rows: Vec<S::Row>, theme: Theme) -> Self {
        Self {
            screen,
            table: TableState::new(rows),
            mode: Mode::Browse,
            status: None,
            theme,
            keymap: Keymap::default(),
            show_detail: true,
            detail: DetailState::default(),
            detail_row: None,
            log_title: String::new(),
            log: Vec::new(),
            log_scroll: 0,
            log_top: false,
        }
    }

    /// Uses `keymap` for navigation keys and help (default qwerty).
    #[must_use]
    pub fn with_keymap(mut self, keymap: Keymap) -> Self {
        self.keymap = keymap;
        self
    }

    /// Active key map.
    #[must_use]
    pub fn keymap(&self) -> Keymap {
        self.keymap
    }

    /// Current mode.
    #[must_use]
    pub fn mode(&self) -> &Mode {
        &self.mode
    }

    /// Status line message, if any.
    #[must_use]
    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// Replaces the status line message.
    pub fn set_status(&mut self, status: impl Into<String>) {
        self.status = Some(status.into());
    }

    /// Whether the detail pane is shown.
    #[must_use]
    pub fn show_detail(&self) -> bool {
        self.show_detail
    }

    /// First line shown in the detail pane.
    #[must_use]
    pub fn detail_scroll(&self) -> u16 {
        self.detail.scroll()
    }

    /// Switches to [`Mode::Running`] with an empty log titled `title`.
    pub fn start_running(&mut self, title: impl Into<String>) {
        self.mode = Mode::Running;
        self.log_title = title.into();
        self.log.clear();
        self.log_scroll = 0;
        self.log_top = false;
    }

    /// Replaces the log by `lines` and its title by `title` (a status table
    /// redrawn on each change); the log is then shown from its first line.
    pub fn replace_log(&mut self, title: impl Into<String>, lines: Vec<Line<'static>>) {
        self.log_title = title.into();
        self.log = lines;
        self.log_top = true;
    }

    /// Appends a progress line (shown while running and when done).
    pub fn push_log(&mut self, line: Line<'static>) {
        self.log.push(line);
    }

    /// Progress lines so far.
    #[must_use]
    pub fn log(&self) -> &[Line<'static>] {
        &self.log
    }

    /// Switches to [`Mode::Done`]; `title` replaces the log title (summary).
    pub fn finish(&mut self, title: impl Into<String>) {
        self.mode = Mode::Done;
        self.log_title = title.into();
    }

    /// Applies one key. Release/repeat events are ignored; Ctrl-C always
    /// quits.
    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        if key.kind != KeyEventKind::Press {
            return Effect::Continue;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Effect::Quit;
        }
        let mode = std::mem::replace(&mut self.mode, Mode::Browse);
        let (mode, effect) = match mode {
            Mode::Browse => self.browse_key(key),
            Mode::Filter => (self.filter_key(key), Effect::Continue),
            Mode::Options { row_id, checklist } => {
                (self.options_key(key, row_id, checklist), Effect::Continue)
            }
            Mode::Help => (Mode::Browse, Effect::Continue),
            Mode::Confirm(dialog) => self.confirm_key(key, dialog),
            Mode::Running => (Mode::Running, Effect::Continue),
            Mode::Done => self.done_key(key),
        };
        self.mode = mode;
        effect
    }

    fn browse_key(&mut self, key: KeyEvent) -> (Mode, Effect) {
        match self.screen.on_key(key, &mut self.table) {
            ScreenKey::Ignored => {}
            ScreenKey::Handled => return (Mode::Browse, Effect::Continue),
            ScreenKey::Status(status) => {
                self.status = Some(status);
                return (Mode::Browse, Effect::Continue);
            }
        }
        self.status = None;
        if let Some(nav) = self.keymap.nav(&key) {
            match nav {
                Nav::Up => self.table.up(),
                Nav::Down => self.table.down(),
                Nav::DetailDown => {
                    let lines = self
                        .table
                        .current()
                        .map_or(0, |row| self.screen.detail(row).len());
                    self.detail.scroll_down(1, lines);
                }
                Nav::DetailUp => self.detail.scroll_up(1),
            }
            return (Mode::Browse, Effect::Continue);
        }
        match key.code {
            KeyCode::PageUp => self.table.page_up(),
            KeyCode::PageDown => self.table.page_down(),
            KeyCode::Home | KeyCode::Char('g') => self.table.home(),
            KeyCode::End | KeyCode::Char('G') => self.table.end(),
            KeyCode::Char(' ') | KeyCode::Tab => {
                if let Err(reason) = self.table.toggle_current() {
                    self.status = Some(reason);
                }
            }
            KeyCode::Char('a') => {
                let added = self.table.select_all_visible();
                self.status = Some(format!("{added} more row(s) selected"));
            }
            KeyCode::Char('n') => {
                self.table.clear_selection();
                self.status = Some("Selection cleared".to_owned());
            }
            KeyCode::Char('/') => return (Mode::Filter, Effect::Continue),
            KeyCode::Char('o') => return (self.open_options(), Effect::Continue),
            KeyCode::Char('d') => self.show_detail = !self.show_detail,
            KeyCode::Enter => return (self.open_review(), Effect::Continue),
            KeyCode::Char('?') => return (Mode::Help, Effect::Continue),
            KeyCode::Char('q') => return (Mode::Browse, Effect::Quit),
            KeyCode::Esc if self.table.query().is_empty() => return (Mode::Browse, Effect::Quit),
            KeyCode::Esc => self.table.set_query(""),
            _ => {}
        }
        (Mode::Browse, Effect::Continue)
    }

    fn filter_key(&mut self, key: KeyEvent) -> Mode {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc | KeyCode::Enter => return Mode::Browse,
            KeyCode::Up => self.table.up(),
            KeyCode::Down => self.table.down(),
            KeyCode::Backspace => {
                let mut query = self.table.query().to_owned();
                query.pop();
                self.table.set_query(query);
            }
            KeyCode::Char('u') if ctrl => self.table.set_query(""),
            KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                let query = format!("{}{c}", self.table.query());
                self.table.set_query(query);
            }
            _ => {}
        }
        Mode::Filter
    }

    fn open_options(&mut self) -> Mode {
        let Some(row) = self.table.current() else {
            self.status = Some("No row under the cursor".to_owned());
            return Mode::Browse;
        };
        if let Some(checklist) = self.screen.options(row) {
            Mode::Options {
                row_id: row.id(),
                checklist,
            }
        } else {
            self.status = Some("No options for this row".to_owned());
            Mode::Browse
        }
    }

    fn options_key(&mut self, key: KeyEvent, row_id: usize, mut checklist: Checklist) -> Mode {
        self.status = None;
        // The checklist knows ↑↓ (and j/k); layout letters become arrows.
        let key = match self.keymap.nav(&key) {
            Some(Nav::Up) => KeyEvent::from(KeyCode::Up),
            Some(Nav::Down) => KeyEvent::from(KeyCode::Down),
            _ => key,
        };
        match checklist.handle_key(key) {
            ChecklistOutcome::Pending(status) => {
                self.status = status;
                Mode::Options { row_id, checklist }
            }
            ChecklistOutcome::Apply => {
                self.screen.apply_options(row_id, &checklist);
                self.status = Some("Options applied".to_owned());
                Mode::Browse
            }
            ChecklistOutcome::Cancel => {
                self.status = Some("Options unchanged".to_owned());
                Mode::Browse
            }
        }
    }

    fn open_review(&mut self) -> Mode {
        let selected = self.table.selected_rows();
        if selected.is_empty() {
            self.status =
                Some("Nothing selected (Space selects the row under the cursor)".to_owned());
            return Mode::Browse;
        }
        match self.screen.review(&selected) {
            Ok(review) => Mode::Confirm(ConfirmDialog::new(
                review.title,
                review.body,
                review.confirm,
            )),
            Err(status) => {
                self.status = Some(status);
                Mode::Browse
            }
        }
    }

    fn confirm_key(&mut self, key: KeyEvent, mut dialog: ConfirmDialog) -> (Mode, Effect) {
        match dialog.handle_key(key) {
            ConfirmOutcome::Pending => (Mode::Confirm(dialog), Effect::Continue),
            ConfirmOutcome::Cancelled => {
                self.status = Some("Cancelled: nothing was changed".to_owned());
                (Mode::Browse, Effect::Continue)
            }
            ConfirmOutcome::Confirmed => {
                let ids = self.table.selected_ids().iter().copied().collect();
                self.start_running("Running…");
                (Mode::Running, Effect::Confirmed(ids))
            }
        }
    }

    fn done_key(&mut self, key: KeyEvent) -> (Mode, Effect) {
        // `log_scroll` counts from the end of a scrolling log, from the
        // start of a status table.
        let back = |scroll: usize| scroll.saturating_sub(1);
        let forth = |scroll: usize| (scroll + 1).min(self.log.len().saturating_sub(1));
        let (up, down): (&dyn Fn(usize) -> usize, &dyn Fn(usize) -> usize) = if self.log_top {
            (&back, &forth)
        } else {
            (&forth, &back)
        };
        match self.keymap.nav(&key) {
            Some(Nav::Up) => self.log_scroll = up(self.log_scroll),
            Some(Nav::Down) => self.log_scroll = down(self.log_scroll),
            _ => return (Mode::Done, Effect::Quit),
        }
        (Mode::Done, Effect::Continue)
    }

    /// Draws the whole screen.
    pub fn render(&mut self, frame: &mut Frame) {
        let area = frame.area();
        self.render_to(area, frame.buffer_mut());
    }

    /// Draws the whole screen into `buf` (tests, custom layouts).
    pub fn render_to(&mut self, area: Rect, buf: &mut Buffer) {
        let [title, body, status, help] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        self.render_title(title, buf);
        if matches!(self.mode, Mode::Running | Mode::Done) {
            self.render_log(body, buf);
        } else {
            self.render_body(body, buf);
        }
        self.render_status(status, buf);
        self.render_help_bar(help, buf);
        match &self.mode {
            Mode::Options { checklist, .. } => checklist.render(body, buf, self.theme),
            Mode::Confirm(dialog) => dialog.render(area, buf, self.theme),
            Mode::Help => self.render_help_popup(area, buf),
            _ => {}
        }
    }

    fn render_title(&self, area: Rect, buf: &mut Buffer) {
        let total = self.table.rows().len();
        let hidden = match self.table.hidden_selected() {
            0 => String::new(),
            n => format!(" ({n} hidden by the filter)"),
        };
        let counts = format!(
            "  {}/{total} rows · {} selected{hidden}",
            self.table.visible_len(),
            self.table.selected_ids().len()
        );
        let line = Line::from(vec![
            Span::styled(self.screen.title(), self.theme.header()),
            Span::styled(counts, self.theme.dim()),
        ]);
        buf.set_line(area.x, area.y, &self.theme.lines(&[line])[0], area.width);
    }

    fn render_body(&mut self, area: Rect, buf: &mut Buffer) {
        let current = self.table.current().map(TableRow::id);
        if current != self.detail_row {
            self.detail.reset();
            self.detail_row = current;
        }
        let side = area.width >= SIDE_BY_SIDE_MIN_WIDTH;
        let (table_area, detail_area) = if !self.show_detail {
            (area, None)
        } else if side {
            let [t, d] =
                Layout::horizontal([Constraint::Percentage(62), Constraint::Percentage(38)])
                    .areas(area);
            (t, Some(d))
        } else if area.height >= 12 {
            let [t, d] = Layout::vertical([Constraint::Percentage(60), Constraint::Percentage(40)])
                .areas(area);
            (t, Some(d))
        } else {
            (area, None)
        };
        let focused = matches!(self.mode, Mode::Browse | Mode::Filter);
        render_table(
            table_area,
            buf,
            &mut self.table,
            self.screen.columns(),
            self.theme,
            focused,
        );
        if let Some(detail_area) = detail_area {
            let lines = self
                .table
                .current()
                .map_or_else(Vec::new, |row| self.screen.detail(row));
            render_detail(detail_area, buf, "Details", &lines, self.detail, self.theme);
        }
    }

    fn render_log(&self, area: Rect, buf: &mut Buffer) {
        let block = Block::default().borders(Borders::ALL).title(Line::styled(
            format!(" {} ", self.log_title),
            self.theme.header(),
        ));
        let inner_height = usize::from(block.inner(area).height);
        let start = if self.log_top {
            self.log_scroll.min(self.log.len().saturating_sub(1))
        } else {
            self.log
                .len()
                .saturating_sub(inner_height + self.log_scroll)
        };
        let lines = self.theme.lines(&self.log[start..]);
        Paragraph::new(lines).block(block).render(area, buf);
    }

    fn render_status(&self, area: Rect, buf: &mut Buffer) {
        let line = if self.mode == Mode::Filter {
            Line::from(vec![
                Span::styled("/", self.theme.key()),
                Span::raw(self.table.query().to_owned()),
                Span::raw("▏"),
            ])
        } else if let Some(status) = &self.status {
            Line::raw(status.clone())
        } else if !self.table.query().is_empty() {
            Line::from(vec![
                Span::styled("filter: ", self.theme.dim()),
                Span::raw(self.table.query().to_owned()),
                Span::styled("  (/ edit · Esc clear)", self.theme.dim()),
            ])
        } else {
            return;
        };
        buf.set_line(area.x, area.y, &self.theme.lines(&[line])[0], area.width);
    }

    fn help_bar_keys(&self) -> Vec<(&'static str, &'static str)> {
        match &self.mode {
            Mode::Browse => {
                // Most useful first: hints that do not fit are dropped from
                // the right; `?` lists everything.
                let mut keys = vec![
                    ("Space", "select"),
                    ("a", "all"),
                    ("/", "filter"),
                    ("o", "options"),
                    ("Enter", "review"),
                    ("?", "help"),
                    ("q", "quit"),
                    (self.keymap.move_keys(), "move"),
                ];
                // A screen key that overrides a default one (`on_key` runs
                // first) takes its place, and the screen's other keys follow
                // it; otherwise they go after the move keys.
                let mut at = keys.len();
                let mut extras = Vec::new();
                for (key, description) in self.screen.help() {
                    if let Some(i) = keys.iter().position(|(k, _)| *k == key) {
                        keys[i] = (key, description);
                        at = i + 1;
                    } else {
                        extras.push((key, description));
                    }
                }
                keys.splice(at..at, extras);
                keys.push(("n", "none"));
                keys
            }
            Mode::Filter => vec![
                ("type", "filter"),
                ("↑↓", "move"),
                ("Enter/Esc", "done"),
                ("Ctrl-U", "clear"),
            ],
            Mode::Options { .. } => vec![
                ("Space", "toggle"),
                ("Enter", "apply"),
                ("Esc", "cancel"),
                (self.keymap.move_hint(), "move"),
            ],
            Mode::Help => vec![("any key", "close")],
            Mode::Confirm(dialog) => match dialog.kind() {
                ConfirmKind::YesNo => vec![("y", "confirm"), ("other", "cancel"), ("↑↓", "scroll")],
                ConfirmKind::Phrase(_) => {
                    vec![("Enter", "confirm"), ("Esc", "cancel"), ("↑↓", "scroll")]
                }
            },
            Mode::Running => vec![("", "running…")],
            Mode::Done => vec![("any key", "exit"), (self.keymap.move_hint(), "scroll")],
        }
    }

    /// Key hints that fit in `area`, dropped from the right when too narrow.
    fn render_help_bar(&self, area: Rect, buf: &mut Buffer) {
        let mut spans = Vec::new();
        let mut used = 0;
        for (key, description) in self.help_bar_keys() {
            let sep = if spans.is_empty() { "" } else { "  " };
            let key_text = if key.is_empty() {
                String::new()
            } else {
                format!("{key} ")
            };
            let width = sep.chars().count()
                + super::table::display_width(&key_text)
                + super::table::display_width(description);
            if used + width > usize::from(area.width) {
                break;
            }
            used += width;
            spans.push(Span::raw(sep));
            spans.push(Span::styled(key_text, self.theme.key()));
            spans.push(Span::styled(description, self.theme.dim()));
        }
        buf.set_line(area.x, area.y, &Line::from(spans), area.width);
    }

    fn render_help_popup(&self, area: Rect, buf: &mut Buffer) {
        // Screen keys override the default ones with the same key.
        let screen = self.screen.help();
        let keys: Vec<(&str, &str)> = browse_keys(self.keymap)
            .into_iter()
            .filter(|(key, _)| screen.iter().all(|(k, _)| k != key))
            .chain(screen.iter().copied())
            .collect();
        let key_width = keys
            .iter()
            .map(|(k, _)| super::table::display_width(k))
            .max()
            .unwrap_or(0);
        let mut lines: Vec<Line<'static>> = keys
            .iter()
            .map(|(key, description)| {
                let pad = key_width - super::table::display_width(key);
                Line::from(vec![
                    Span::styled(format!("{key}{}  ", " ".repeat(pad)), self.theme.key()),
                    Span::raw(*description),
                ])
            })
            .collect();
        let other = match self.keymap {
            Keymap::Qwerty => "bepo",
            Keymap::Bepo => "qwerty",
        };
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            format!(
                "Layout: {} ({OVERRIDE_VAR}={other} overrides)",
                self.keymap.name()
            ),
            self.theme.dim(),
        ));
        let width = lines.iter().map(Line::width).max().unwrap_or(0) + 4;
        let popup = popup_area(area, width, lines.len() + 2);
        Clear.render(popup, buf);
        Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(Line::styled(" Keys ", self.theme.header())),
            )
            .render(popup, buf);
    }
}
