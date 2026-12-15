//! App-level tests: key transitions and `insta` snapshots of a demo screen.

use std::collections::BTreeMap;

use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;

use super::app::{App, Effect, Mode, Review, Screen, ScreenKey};
use super::checklist::{Checklist, ChecklistItem};
use super::confirm::ConfirmKind;
use super::keymap::Keymap;
use super::table::{Cell, ColumnSpec, TableRow, TableState};
use super::theme::Theme;

const LONG_BRANCH: &str = "feature/an-extremely-long-branch-name-that-keeps-going-on-ok";

#[derive(Debug, Clone)]
struct DemoRow {
    id: usize,
    branch: &'static str,
    files: &'static str,
    pr: &'static str,
    risk: &'static str,
    commit: &'static str,
    path: &'static str,
}

impl TableRow for DemoRow {
    fn id(&self) -> usize {
        self.id
    }

    fn cells(&self) -> Vec<Cell> {
        let color = match self.risk {
            "safe" => Color::Green,
            "unmerged" => Color::Yellow,
            "primary" => Color::Reset,
            _ => Color::Red,
        };
        vec![
            Cell::new(self.branch),
            Cell::new(self.files),
            Cell::new(self.pr),
            Cell::new(self.risk).style(Style::new().fg(color)),
            Cell::new(self.commit),
            Cell::new(self.path),
        ]
    }

    fn search_text(&self) -> String {
        self.branch.to_owned()
    }

    fn selectable(&self) -> Result<(), String> {
        if self.risk == "primary" {
            Err(format!(
                "{}: primary checkout, cannot be removed",
                self.branch
            ))
        } else {
            Ok(())
        }
    }
}

const COLUMNS: [ColumnSpec; 6] = [
    ColumnSpec::new("BRANCH", 24).priority(9),
    ColumnSpec::new("FILES", 5).max(10).priority(6),
    ColumnSpec::new("PR", 4).max(8).priority(5).right(),
    ColumnSpec::new("RISK", 6).max(24).priority(8),
    ColumnSpec::new("LAST COMMIT", 10).max(40).priority(2),
    ColumnSpec::new("PATH", 20).priority(1).grow(),
];

#[derive(Default)]
struct DemoScreen {
    delete_branch: BTreeMap<usize, bool>,
}

impl Screen for DemoScreen {
    type Row = DemoRow;

    fn title(&self) -> String {
        "worktree cleanup".to_owned()
    }

    fn columns(&self) -> &[ColumnSpec] {
        &COLUMNS
    }

    fn detail(&self, row: &DemoRow) -> Vec<Line<'static>> {
        vec![
            Line::styled(row.branch, Style::new().add_modifier(Modifier::BOLD)),
            Line::raw(format!("path: {}", row.path)),
            Line::raw(format!("risk: {}", row.risk)),
            Line::raw(format!(
                "delete local branch: {}",
                self.delete_branch.get(&row.id).copied().unwrap_or(true)
            )),
        ]
    }

    fn options(&self, row: &DemoRow) -> Option<Checklist> {
        Some(Checklist::new(
            row.branch,
            vec![
                ChecklistItem::new(
                    "delete local branch",
                    self.delete_branch.get(&row.id).copied().unwrap_or(true),
                ),
                ChecklistItem::disabled("delete Neon branch", false, "no Neon branch"),
            ],
        ))
    }

    fn apply_options(&mut self, row_id: usize, options: &Checklist) {
        self.delete_branch.insert(row_id, options.checked(0));
    }

    fn review(&mut self, selected: &[&DemoRow]) -> Result<Review, String> {
        let mut body = Vec::new();
        for row in selected {
            body.push(Line::raw(format!("• {}  [{}]", row.branch, row.risk)));
            body.push(Line::raw(format!("    git worktree remove {}", row.path)));
        }
        let confirm = if selected.iter().all(|row| row.risk == "safe") {
            ConfirmKind::YesNo
        } else {
            ConfirmKind::Phrase("discard changes".to_owned())
        };
        Ok(Review {
            title: format!("Remove {} worktree(s)", selected.len()),
            body,
            confirm,
        })
    }

    fn on_key(&mut self, key: KeyEvent, table: &mut TableState<DemoRow>) -> ScreenKey {
        if key.code == KeyCode::Char('u') {
            let added = table.select_visible_where(|row| row.risk.contains("unmerged"));
            return ScreenKey::Status(format!("{added} unmerged selected"));
        }
        ScreenKey::Ignored
    }

    fn help(&self) -> Vec<(&'static str, &'static str)> {
        vec![("u", "unmerged")]
    }
}

fn rows() -> Vec<DemoRow> {
    vec![
        DemoRow {
            id: 0,
            branch: "main",
            files: "clean",
            pr: "none",
            risk: "primary",
            commit: "2026-12-14 Merge pull request #41",
            path: "/Users/dev/progenes/phoenix",
        },
        DemoRow {
            id: 1,
            branch: LONG_BRANCH,
            files: "dirty (3)",
            pr: "#128",
            risk: "unmerged,dirty",
            commit: "2026-12-10 WIP: rework the insemination planner wizard",
            path: "/Users/dev/progenes/phoenix/.worktrees/long",
        },
        DemoRow {
            id: 2,
            branch: "fix/日本語-ブランチ",
            files: "clean",
            pr: "#7",
            risk: "safe",
            commit: "2026-11-02 修正",
            path: "/Users/dev/progenes/phoenix/.worktrees/jp",
        },
        DemoRow {
            id: 3,
            branch: "chore/deps",
            files: "clean",
            pr: "#130",
            risk: "safe",
            commit: "2026-12-01 chore(deps): bump",
            path: "/Users/dev/progenes/phoenix/.worktrees/deps",
        },
        DemoRow {
            id: 4,
            branch: "feature/login",
            files: "clean",
            pr: "?",
            risk: "unmerged",
            commit: "2026-12-12 feat: login page",
            path: "/Users/dev/progenes/phoenix/.worktrees/login",
        },
    ]
}

fn app() -> App<DemoScreen> {
    App::new(DemoScreen::default(), rows(), Theme::new(true))
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ch(c: char) -> KeyEvent {
    key(KeyCode::Char(c))
}

fn press(app: &mut App<DemoScreen>, keys: &[KeyEvent]) -> Effect {
    let mut last = Effect::Continue;
    for &k in keys {
        last = app.handle_key(k);
    }
    last
}

fn type_text(app: &mut App<DemoScreen>, text: &str) {
    for c in text.chars() {
        assert_eq!(app.handle_key(ch(c)), Effect::Continue);
    }
}

fn draw(app: &mut App<DemoScreen>, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();
    terminal
}

// ---- transitions -------------------------------------------------------

#[test]
fn toggling_an_unselectable_row_shows_the_reason() {
    let mut app = app();
    assert_eq!(app.handle_key(ch(' ')), Effect::Continue);
    assert!(app.table.selected_ids().is_empty());
    let status = app.status().unwrap();
    assert!(status.contains("primary checkout"), "{status}");
    // Any other key clears the message.
    app.handle_key(ch('j'));
    assert_eq!(app.status(), None);
    app.handle_key(key(KeyCode::Tab));
    assert!(app.table.is_selected(1));
}

#[test]
fn select_all_visible_skips_unselectable_rows() {
    let mut app = app();
    press(&mut app, &[ch('a')]);
    assert_eq!(
        app.table.selected_ids().iter().copied().collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    press(&mut app, &[ch('n')]);
    assert!(app.table.selected_ids().is_empty());
}

#[test]
fn filter_mode_and_escape_sequence() {
    let mut app = app();
    press(&mut app, &[ch('/')]);
    assert_eq!(app.mode(), &Mode::Filter);
    // `q` is typed, not a quit, while filtering.
    type_text(&mut app, "login$ q");
    press(
        &mut app,
        &[key(KeyCode::Backspace), key(KeyCode::Backspace)],
    );
    assert_eq!(app.table.query(), "login$");
    assert_eq!(app.table.visible_len(), 1);
    // Esc leaves filter mode, keeping the query.
    assert_eq!(app.handle_key(key(KeyCode::Esc)), Effect::Continue);
    assert_eq!(app.mode(), &Mode::Browse);
    assert_eq!(app.table.query(), "login$");
    // Esc again clears it, then quits.
    assert_eq!(app.handle_key(key(KeyCode::Esc)), Effect::Continue);
    assert_eq!(app.table.query(), "");
    assert_eq!(app.table.visible_len(), 5);
    assert_eq!(app.handle_key(key(KeyCode::Esc)), Effect::Quit);
}

#[test]
fn selection_survives_filtering() {
    let mut app = app();
    press(&mut app, &[ch('j'), ch(' '), ch('/')]);
    type_text(&mut app, "deps");
    press(&mut app, &[key(KeyCode::Enter), ch(' ')]);
    assert_eq!(
        app.table.selected_ids().iter().copied().collect::<Vec<_>>(),
        [1, 3]
    );
    assert_eq!(app.table.hidden_selected(), 1);
}

#[test]
fn quit_keys() {
    assert_eq!(app().handle_key(ch('q')), Effect::Quit);
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    // Ctrl-C quits from every mode, even while typing a phrase or running.
    let mut app = app();
    press(&mut app, &[ch('j'), ch(' '), key(KeyCode::Enter)]);
    assert!(matches!(app.mode(), Mode::Confirm(_)));
    assert_eq!(app.handle_key(ctrl_c), Effect::Quit);
    let mut app = self::app();
    press(&mut app, &[ch('/')]);
    assert_eq!(app.handle_key(ctrl_c), Effect::Quit);
    app.start_running("x");
    assert_eq!(app.handle_key(ctrl_c), Effect::Quit);
}

#[test]
fn key_release_events_are_ignored() {
    let mut app = app();
    let mut release = ch('q');
    release.kind = KeyEventKind::Release;
    assert_eq!(app.handle_key(release), Effect::Continue);
}

#[test]
fn enter_without_selection_explains() {
    let mut app = app();
    press(&mut app, &[key(KeyCode::Enter)]);
    assert_eq!(app.mode(), &Mode::Browse);
    assert!(app.status().unwrap().contains("Nothing selected"));
}

#[test]
fn phrase_confirmation_needs_the_exact_phrase() {
    let mut app = app();
    press(&mut app, &[ch('j'), ch(' '), key(KeyCode::Enter)]);
    type_text(&mut app, "discard change");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Effect::Continue);
    assert!(matches!(app.mode(), Mode::Confirm(_)));
    // `q` is part of the input, not a quit.
    type_text(&mut app, "q");
    press(&mut app, &[key(KeyCode::Backspace)]);
    type_text(&mut app, "s");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Effect::Confirmed(vec![1])
    );
    assert_eq!(app.mode(), &Mode::Running);
}

#[test]
fn escape_cancels_the_confirmation() {
    let mut app = app();
    press(&mut app, &[ch('j'), ch(' '), key(KeyCode::Enter)]);
    type_text(&mut app, "discard changes");
    assert_eq!(app.handle_key(key(KeyCode::Esc)), Effect::Continue);
    assert_eq!(app.mode(), &Mode::Browse);
    assert!(app.status().unwrap().contains("Cancelled"));
    assert!(app.table.is_selected(1));
}

#[test]
fn yes_no_confirmation() {
    let mut app = app();
    press(&mut app, &[ch('G'), ch('k'), ch(' '), key(KeyCode::Enter)]);
    assert_eq!(app.handle_key(ch('n')), Effect::Continue);
    assert_eq!(app.mode(), &Mode::Browse);
    press(&mut app, &[key(KeyCode::Enter)]);
    assert_eq!(app.handle_key(ch('y')), Effect::Confirmed(vec![3]));
}

#[test]
fn options_apply_on_enter_and_discard_on_escape() {
    let mut app = app();
    press(&mut app, &[ch('j'), ch('o')]);
    assert!(matches!(app.mode(), Mode::Options { row_id: 1, .. }));
    press(&mut app, &[ch(' '), key(KeyCode::Esc)]);
    assert_eq!(app.mode(), &Mode::Browse);
    assert!(app.screen.delete_branch.is_empty());
    press(&mut app, &[ch('o'), ch(' '), key(KeyCode::Down), ch(' ')]);
    assert!(app.status().unwrap().contains("no Neon branch"));
    press(&mut app, &[key(KeyCode::Enter)]);
    assert_eq!(app.screen.delete_branch.get(&1), Some(&false));
}

#[test]
fn screen_shortcuts_run_before_the_default_map() {
    let mut app = app();
    press(&mut app, &[ch('u')]);
    assert_eq!(app.status(), Some("2 unmerged selected"));
    assert_eq!(
        app.table.selected_ids().iter().copied().collect::<Vec<_>>(),
        [1, 4]
    );
}

#[test]
fn help_and_detail_toggles() {
    let mut app = app();
    press(&mut app, &[ch('?')]);
    assert_eq!(app.mode(), &Mode::Help);
    press(&mut app, &[ch('x')]);
    assert_eq!(app.mode(), &Mode::Browse);
    assert!(app.show_detail());
    press(&mut app, &[ch('d')]);
    assert!(!app.show_detail());
}

// ---- key maps ----------------------------------------------------------

fn bepo() -> App<DemoScreen> {
    app().with_keymap(Keymap::Bepo)
}

#[test]
fn bepo_moves_with_s_r_and_scrolls_details_with_shift() {
    let mut app = bepo();
    press(&mut app, &[ch('s'), ch('s')]);
    assert_eq!(app.table.cursor(), 2);
    press(&mut app, &[ch('r')]);
    assert_eq!(app.table.cursor(), 1);
    // qwerty letters keep working.
    press(&mut app, &[ch('j'), ch('k')]);
    assert_eq!(app.table.cursor(), 1);
    press(&mut app, &[ch('S'), ch('S')]);
    assert_eq!(app.detail_scroll(), 2);
    press(&mut app, &[ch('R')]);
    assert_eq!(app.detail_scroll(), 1);
    press(&mut app, &[ch('J'), ch('K'), ch('K')]);
    assert_eq!(app.detail_scroll(), 0);
    assert_eq!(app.mode(), &Mode::Browse);
    assert!(app.table.selected_ids().is_empty());
}

#[test]
fn qwerty_ignores_s_r() {
    let mut app = app();
    press(&mut app, &[ch('s'), ch('S'), ch('r'), ch('R')]);
    assert_eq!(app.table.cursor(), 0);
    assert_eq!(app.detail_scroll(), 0);
    assert_eq!(app.mode(), &Mode::Browse);
    assert!(app.table.selected_ids().is_empty());
    press(&mut app, &[ch('J')]);
    assert_eq!(app.detail_scroll(), 1);
}

#[test]
fn bepo_moves_in_options_and_done() {
    let mut app = bepo();
    press(&mut app, &[ch('s'), ch('o'), ch('s')]);
    let Mode::Options { checklist, .. } = app.mode() else {
        panic!("not in options: {:?}", app.mode());
    };
    assert_eq!(checklist.cursor(), 1);
    press(&mut app, &[ch('r'), ch(' '), key(KeyCode::Enter)]);
    assert_eq!(app.screen.delete_branch.get(&1), Some(&false));

    app.start_running("Removing");
    app.push_log(Line::raw("a"));
    app.push_log(Line::raw("b"));
    app.finish("done");
    assert_eq!(app.handle_key(ch('r')), Effect::Continue);
    assert_eq!(app.handle_key(ch('s')), Effect::Continue);
    assert_eq!(app.handle_key(ch('x')), Effect::Quit);
    // In qwerty, `s` is "any other key".
    let mut app = self::app();
    app.start_running("Removing");
    app.finish("done");
    assert_eq!(app.handle_key(ch('s')), Effect::Quit);
}

#[test]
fn s_r_are_text_in_filter_and_phrase_in_every_keymap() {
    for keymap in [Keymap::Qwerty, Keymap::Bepo] {
        let mut app = app().with_keymap(keymap);
        press(&mut app, &[ch('/')]);
        type_text(&mut app, "sRrS");
        assert_eq!(app.table.query(), "sRrS", "{keymap:?}");
        assert_eq!(app.mode(), &Mode::Filter);
        press(&mut app, &[key(KeyCode::Esc), key(KeyCode::Esc)]);
        assert_eq!(app.table.query(), "");

        press(&mut app, &[ch('j'), ch(' '), key(KeyCode::Enter)]);
        type_text(&mut app, "discard changes");
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Effect::Confirmed(vec![1]),
            "{keymap:?}"
        );
    }
}

#[test]
fn done_mode_quits_on_any_key_but_scrolling() {
    let mut app = app();
    app.start_running("Removing");
    app.push_log(Line::raw("removed a"));
    assert_eq!(app.handle_key(ch('q')), Effect::Continue);
    app.finish("1 removed, 0 failed");
    assert_eq!(app.log().len(), 1);
    assert_eq!(app.handle_key(key(KeyCode::Up)), Effect::Continue);
    assert_eq!(app.handle_key(ch('j')), Effect::Continue);
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Effect::Quit);
    assert_eq!(app.handle_key(ch('x')), Effect::Quit);
}

// ---- rendering ---------------------------------------------------------

/// Browsing: cursor on the long branch, `chore/deps` selected.
fn browsing() -> App<DemoScreen> {
    let mut app = app();
    press(&mut app, &[ch('G'), ch('k'), ch(' '), ch('g'), ch('j')]);
    app
}

#[test]
fn snapshot_browse_80() {
    assert_snapshot!(draw(&mut browsing(), 80, 24).backend());
}

#[test]
fn snapshot_browse_160() {
    assert_snapshot!(draw(&mut browsing(), 160, 16).backend());
}

#[test]
fn snapshot_filter_active_80() {
    let mut app = browsing();
    press(&mut app, &[ch('/')]);
    type_text(&mut app, "feat");
    assert_snapshot!(draw(&mut app, 80, 16).backend());
}

#[test]
fn snapshot_unselectable_status_80() {
    let mut app = app();
    press(&mut app, &[ch('d'), ch(' ')]);
    assert_snapshot!(draw(&mut app, 80, 10).backend());
}

#[test]
fn snapshot_confirm_yes_no_80() {
    let mut app = app();
    press(
        &mut app,
        &[
            ch('G'),
            ch('k'),
            ch(' '),
            ch('k'),
            ch(' '),
            key(KeyCode::Enter),
        ],
    );
    assert!(matches!(app.mode(), Mode::Confirm(_)));
    assert_snapshot!(draw(&mut app, 80, 20).backend());
}

#[test]
fn snapshot_confirm_phrase_80() {
    let mut app = browsing();
    press(&mut app, &[ch(' '), key(KeyCode::Enter)]);
    type_text(&mut app, "discard ch");
    assert_snapshot!(draw(&mut app, 80, 20).backend());
}

#[test]
fn snapshot_confirm_phrase_mismatch_160() {
    let mut app = browsing();
    press(&mut app, &[ch(' '), key(KeyCode::Enter)]);
    type_text(&mut app, "discard");
    press(&mut app, &[key(KeyCode::Enter)]);
    assert_snapshot!(draw(&mut app, 160, 20).backend());
}

#[test]
fn snapshot_options_80() {
    let mut app = browsing();
    press(&mut app, &[ch('o')]);
    assert_snapshot!(draw(&mut app, 80, 20).backend());
}

#[test]
fn snapshot_help_80() {
    let mut app = app();
    press(&mut app, &[ch('?')]);
    assert_snapshot!(draw(&mut app, 80, 24).backend());
}

#[test]
fn snapshot_help_bepo_80() {
    let mut app = bepo();
    press(&mut app, &[ch('?')]);
    assert_snapshot!(draw(&mut app, 80, 24).backend());
}

#[test]
fn snapshot_done_80() {
    let mut app = app();
    app.start_running("Removing");
    app.push_log(Line::raw("✓ removed worktree .worktrees/deps"));
    app.push_log(Line::raw("✓ deleted branch chore/deps"));
    app.push_log(Line::raw("✗ git branch -d feature/login: not fully merged"));
    app.finish("1 removed, 1 failed");
    assert_snapshot!(draw(&mut app, 80, 10).backend());
}

#[test]
fn styles_cursor_unselectable_and_colors() {
    let terminal = draw(&mut browsing(), 80, 24);
    let buf = terminal.backend().buffer();
    // Row 0 (main, unselectable) is drawn dim on screen line 2.
    assert!(buf[(5, 2)].modifier.contains(Modifier::DIM));
    // Row 1 (cursor) is reversed across the whole width.
    assert!(buf[(0, 3)].modifier.contains(Modifier::REVERSED));
    assert!(buf[(79, 3)].modifier.contains(Modifier::REVERSED));
    // Header is bold.
    assert!(buf[(5, 1)].modifier.contains(Modifier::BOLD));
    // The RISK cell of a safe row is green; without color it is not.
    let risk_x = (0..80)
        .find(|&x| buf[(x, 4)].symbol() == "s" && buf[(x + 1, 4)].symbol() == "a")
        .unwrap();
    assert_eq!(buf[(risk_x, 4)].fg, Color::Green);
    let mut plain = App::new(DemoScreen::default(), rows(), Theme::new(false));
    press(&mut plain, &[ch('j')]);
    let terminal = draw(&mut plain, 80, 24);
    assert_eq!(terminal.backend().buffer()[(risk_x, 4)].fg, Color::Reset);
}
