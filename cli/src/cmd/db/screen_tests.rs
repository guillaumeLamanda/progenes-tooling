//! `DbScreen`: cells, colors, shortcuts, review, and `insta` snapshots.

use std::path::PathBuf;

use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::*;
use crate::cmd::db::plan::IN_USE_PHRASE;
use crate::sys::gh::PullRequest;
use crate::sys::neon::NeonBranch;
use crate::tui::app::{App, Effect, Mode};
use crate::tui::keymap::Keymap;
use crate::tui::theme::Theme;

const LONG: &str = "preview/feature/an-extremely-long-branch-name-that-keeps-going-on";

fn pr(number: u64, state: PrState) -> PrLookup {
    PrLookup::Found(PullRequest {
        number,
        state,
        head_oid: String::new(),
        updated_at: "2026-12-01T00:00:00Z".into(),
        url: format!("https://github.com/progenes/phoenix/pull/{number}"),
        title: "t".into(),
    })
}

fn row(id: usize, name: &str, state: &str, updated: &str) -> NeonBranchRow {
    NeonBranchRow {
        id,
        branch: NeonBranch {
            id: format!("br-{id}-{}", name.rsplit('/').next().unwrap_or(name)),
            name: name.into(),
            parent_id: Some("br-main".into()),
            default: false,
            protected: false,
            state: state.into(),
            created_at: Some("2026-01-01T09:00:00Z".into()),
            updated_at: Some(format!("{updated}T10:00:00Z")),
        },
        git_branch: None,
        worktree: None,
        pr: PrLookup::None,
        orphan: true,
    }
}

/// 0 archived orphan, 1 archived with an open PR, 2 orphan (merged PR),
/// 3 long name with a local branch and a worktree, 4 local branch only,
/// 5 PR unknown.
fn inventory() -> NeonInventory {
    let mut rows = vec![
        row(0, "preview/old-spike", "archived", "2026-02-01"),
        row(1, "preview/feat/paused", "archived", "2026-03-01"),
        row(2, "preview/fix/merged", "ready", "2026-04-01"),
        row(3, LONG, "ready", "2026-05-01"),
        row(4, "preview/chore/local", "ready", "2026-06-01"),
        row(5, "preview/unknown", "ready", "2026-07-01"),
    ];
    rows[1].pr = pr(41, PrState::Open);
    rows[1].orphan = false;
    rows[2].pr = pr(39, PrState::Merged);
    rows[3].git_branch = Some(LONG.trim_start_matches("preview/").into());
    rows[3].worktree = Some(PathBuf::from("/Users/dev/progenes/phoenix/.worktrees/long"));
    rows[3].pr = pr(42, PrState::Open);
    rows[3].orphan = false;
    rows[4].git_branch = Some("chore/local".into());
    rows[4].orphan = false;
    rows[5].pr = PrLookup::Unknown;
    rows[5].orphan = false;
    NeonInventory {
        rows,
        warnings: Vec::new(),
    }
}

fn app() -> App<DbScreen> {
    let inv = inventory();
    let rows = inv.rows.clone();
    App::new(
        DbScreen::new(inv, "proj-123", false),
        rows,
        Theme::new(true),
    )
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn press(app: &mut App<DbScreen>, codes: &[KeyCode]) -> Effect {
    let mut last = Effect::Continue;
    for &code in codes {
        last = app.handle_key(key(code));
    }
    last
}

fn type_text(app: &mut App<DbScreen>, text: &str) {
    for c in text.chars() {
        app.handle_key(key(KeyCode::Char(c)));
    }
}

fn draw(app: &mut App<DbScreen>, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();
    terminal
}

fn review_for(ids: &[usize]) -> (Review, NeonPlan) {
    let mut screen = DbScreen::new(inventory(), "proj-123", false);
    let inv = inventory();
    let rows: Vec<&NeonBranchRow> = ids.iter().map(|&id| &inv.rows[id]).collect();
    let review = screen.review(&rows).unwrap();
    (review, screen.take_plan().unwrap())
}

fn selected(app: &App<DbScreen>) -> Vec<usize> {
    app.table.selected_ids().iter().copied().collect()
}

// ---- cells and colors ----------------------------------------------------

#[test]
fn cells_follow_list_output_and_color_state_links_and_orphans() {
    let inv = inventory();
    let cell = |id: usize, col: usize| inv.rows[id].cells()[col].clone();
    for r in &inv.rows {
        let cells: Vec<String> = r.cells().into_iter().map(|c| c.text).collect();
        assert_eq!(cells, neon_cells(r), "same text as --list");
        assert_eq!(cells.len(), COLUMNS.len());
        assert!(r.selectable().is_ok());
    }
    assert_eq!(cell(0, STATE).text, "archived");
    assert_eq!(cell(0, STATE).style.fg, Some(Color::Yellow));
    assert!(cell(0, STATE).style.add_modifier.contains(Modifier::DIM));
    assert_eq!(cell(2, STATE).style, Style::new());
    assert_eq!(cell(0, ORPHAN).text, "yes");
    assert_eq!(cell(0, ORPHAN).style.fg, Some(Color::Green));
    assert_eq!(cell(4, ORPHAN).text, "no");
    assert_eq!(cell(4, ORPHAN).style, Style::new());
    assert_eq!(cell(3, GIT_BRANCH).style.fg, Some(Color::Yellow));
    assert_eq!(cell(3, WORKTREE).style.fg, Some(Color::Yellow));
    assert_eq!(cell(3, PR).text, "#42 open");
    assert_eq!(cell(3, PR).style.fg, Some(Color::Yellow));
    assert_eq!(cell(2, PR).style, Style::new(), "merged PR: not in use");
    assert_eq!(cell(5, PR).text, "?");
    // NO_COLOR: the theme strips colors when rendering.
    let plain = Theme::new(false).style(cell(0, ORPHAN).style);
    assert_eq!(plain.fg, None);
}

#[test]
fn detail_lists_ids_dates_links_pr_and_orphan_reason() {
    let s = DbScreen::new(inventory(), "proj-123", false);
    let inv = inventory();
    let long = lines_text(&s.detail(&inv.rows[3]));
    for needle in [
        LONG,
        "id:       br-3-an-extremely-long-branch-name-that-keeps-going-on",
        "state:    ready",
        "created:  2026-01-01T09:00:00Z",
        "updated:  2026-05-01T10:00:00Z",
        "parent:   br-main",
        "git:      feature/an-extremely-long-branch-name-that-keeps-going-on",
        "worktree: /Users/dev/progenes/phoenix/.worktrees/long",
        "PR:       #42 open https://github.com/progenes/phoenix/pull/42",
        "not orphan: local git branch feature/an-extremely",
        "; worktree /Users/dev/progenes/phoenix/.worktrees/long still uses it; PR #42 is open",
    ] {
        assert!(long.contains(needle), "missing {needle:?} in:\n{long}");
    }
    let merged = lines_text(&s.detail(&inv.rows[2]));
    assert!(
        merged.contains("orphan: no local git branch, no worktree, PR #39 is merged"),
        "{merged}"
    );
    assert!(merged.contains("worktree: none") && merged.contains("git:      no local branch"));
    let old = lines_text(&s.detail(&inv.rows[0]));
    assert!(
        old.contains("orphan: no local git branch, no worktree, no PR"),
        "{old}"
    );
    let unknown = lines_text(&s.detail(&inv.rows[5]));
    assert!(unknown.contains("PR:       unknown (GitHub unavailable)"));
    assert!(
        unknown.contains("not orphan: PR status unknown"),
        "{unknown}"
    );
}

// ---- shortcuts -------------------------------------------------------------

#[test]
fn o_and_shift_a_select_visible_orphans_and_archived() {
    let mut a = app();
    press(&mut a, &[KeyCode::Char('o')]);
    assert!(matches!(a.mode(), Mode::Browse), "no options checklist");
    assert_eq!(selected(&a), [0, 2]);
    assert_eq!(a.status(), Some("2 more orphan(s) selected"));
    press(&mut a, &[KeyCode::Char('A')]);
    assert_eq!(selected(&a), [0, 1, 2]);
    assert_eq!(a.status(), Some("1 more archived branch(es) selected"));

    // With a filter: only the visible rows.
    let mut a = app_with_filter("merged");
    press(&mut a, &[KeyCode::Char('o')]);
    assert_eq!(selected(&a), [2]);
    let mut a = app_with_filter("paused");
    press(&mut a, &[KeyCode::Char('o'), KeyCode::Char('A')]);
    assert_eq!(selected(&a), [1], "paused is archived but not orphan");

    // Shift+A as terminals send it.
    let mut a = app();
    a.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT));
    assert_eq!(selected(&a), [0, 1]);
    // Ctrl-O is not the shortcut.
    let mut a = app();
    a.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    assert_eq!(selected(&a), Vec::<usize>::new());
}

fn app_with_filter(query: &str) -> App<DbScreen> {
    let mut app = app();
    press(&mut app, &[KeyCode::Char('/')]);
    type_text(&mut app, query);
    press(&mut app, &[KeyCode::Enter]);
    assert_eq!(app.table.query(), query);
    app
}

#[test]
fn bepo_navigation_keeps_o_and_a_free() {
    let inv = inventory();
    let rows = inv.rows.clone();
    let mut app = App::new(
        DbScreen::new(inv, "proj-123", false),
        rows,
        Theme::new(true),
    )
    .with_keymap(Keymap::Bepo);
    press(
        &mut app,
        &[KeyCode::Char('s'), KeyCode::Char('s'), KeyCode::Char(' ')],
    );
    assert_eq!(selected(&app), [2]);
    press(&mut app, &[KeyCode::Char('r'), KeyCode::Char(' ')]);
    assert_eq!(selected(&app), [1, 2]);
    press(&mut app, &[KeyCode::Char('o')]);
    assert_eq!(selected(&app), [0, 1, 2]);
}

// ---- review --------------------------------------------------------------

#[test]
fn review_of_orphans_and_archived_asks_y() {
    let (review, plan) = review_for(&[0, 2]);
    assert_eq!(review.title, "Delete 2 Neon branches");
    assert_eq!(review.confirm, ConfirmKind::YesNo);
    assert_eq!(plan.rows.len(), 2);
    let body = lines_text(&review.body);
    assert!(
        body.starts_with(
            "Orphans: 2 · archived: 1 · in use: 0\n\n• preview/old-spike  [archived]  orphan\n    neon branches delete br-0-old-spike\n"
        ),
        "{body}"
    );
    assert!(!body.contains('⚠'), "{body}");
}

#[test]
fn review_with_a_branch_in_use_asks_the_phrase() {
    let (review, _) = review_for(&[0, 3]);
    assert_eq!(review.title, "Delete 2 Neon branches");
    assert_eq!(review.confirm, ConfirmKind::Phrase(IN_USE_PHRASE.into()));
    let body = lines_text(&review.body);
    for needle in [
        "Orphans: 1 · archived: 1 · in use: 1\n⚠ 1 branch still in use",
        &format!("• {LONG}  [ready]\n"),
        "⚠ local git branch feature/an-extremely-long-branch-name-that-keeps-going-on still exists",
        "⚠ worktree /Users/dev/progenes/phoenix/.worktrees/long still uses it",
        "⚠ PR #42 is open",
    ] {
        assert!(body.contains(needle), "missing {needle:?} in:\n{body}");
    }
    // Local branch only, archived with an open PR, PR unknown: phrase too.
    for ids in [[2, 4], [0, 1], [0, 5]] {
        assert_eq!(
            review_for(&ids).0.confirm,
            ConfirmKind::Phrase(IN_USE_PHRASE.into()),
            "{ids:?}"
        );
    }
    let unknown = lines_text(&review_for(&[5]).0.body);
    assert!(
        unknown.contains("⚠ Some links could not be checked"),
        "{unknown}"
    );
}

#[test]
fn dry_run_titles_and_summary() {
    let mut s = DbScreen::new(inventory(), "proj-123", true);
    let inv = inventory();
    assert_eq!(s.title(), "db cleanup (dry run) · proj-123");
    let review = s.review(&[&inv.rows[2]]).unwrap();
    assert_eq!(review.title, "Dry run: delete 1 Neon branch");
    assert!(plan_text(s.plan().unwrap()).contains("neon branches delete br-2-merged\n"));
    assert_eq!(
        summary(&NeonReport {
            deleted: 2,
            failed: 1,
            not_run: 0
        }),
        "2 deleted, 1 failed"
    );
    assert_eq!(
        summary(&NeonReport {
            deleted: 1,
            failed: 0,
            not_run: 3
        }),
        "1 deleted, 0 failed · 3 not run (interrupted)"
    );
}

// ---- snapshots -------------------------------------------------------------

/// Orphans selected with `o`, cursor on the long in-use row.
fn browsing() -> App<DbScreen> {
    let mut app = app();
    press(
        &mut app,
        &[
            KeyCode::Char('o'),
            KeyCode::Char('j'),
            KeyCode::Char('j'),
            KeyCode::Char('j'),
        ],
    );
    app
}

#[test]
fn snapshot_browse_80() {
    assert_snapshot!(draw(&mut browsing(), 80, 30).backend());
}

#[test]
fn snapshot_browse_160() {
    assert_snapshot!(draw(&mut browsing(), 160, 22).backend());
}

#[test]
fn snapshot_review_phrase_80() {
    let mut app = browsing();
    press(&mut app, &[KeyCode::Char(' '), KeyCode::Enter]);
    assert!(matches!(app.mode(), Mode::Confirm(_)));
    type_text(&mut app, "delete in");
    assert_snapshot!(draw(&mut app, 80, 40).backend());
}

#[test]
fn snapshot_review_phrase_160() {
    let mut app = browsing();
    press(&mut app, &[KeyCode::Char(' '), KeyCode::Enter]);
    assert_snapshot!(draw(&mut app, 160, 30).backend());
}

#[test]
fn snapshot_done_80() {
    let mut app = browsing();
    press(&mut app, &[KeyCode::Char(' '), KeyCode::Enter]);
    type_text(&mut app, IN_USE_PHRASE);
    assert!(
        matches!(app.handle_key(key(KeyCode::Enter)), Effect::Confirmed(ids) if ids == [0, 2, 3])
    );
    let events = [
        NeonEvent::Started {
            id: 0,
            name: "preview/old-spike".into(),
            branch_id: "br-0-old-spike".into(),
        },
        NeonEvent::Deleted {
            id: 0,
            branch_id: "br-0-old-spike".into(),
        },
        NeonEvent::Started {
            id: 2,
            name: "preview/fix/merged".into(),
            branch_id: "br-2-merged".into(),
        },
        NeonEvent::Refused {
            id: 2,
            reason: "br-2-merged no longer exists".into(),
        },
        NeonEvent::Started {
            id: 3,
            name: LONG.into(),
            branch_id: "br-3-long".into(),
        },
        NeonEvent::Failed {
            id: 3,
            branch_id: "br-3-long".into(),
            error: "cannot delete Neon branch br-3-long: neon: boom".into(),
        },
    ];
    for event in &events {
        for line in event_lines(event) {
            app.push_log(line);
        }
    }
    let summary = summary(&NeonReport {
        deleted: 1,
        failed: 2,
        not_run: 0,
    });
    app.push_log(Line::raw(""));
    app.push_log(Line::raw(summary.clone()));
    app.finish(summary);
    assert_snapshot!(draw(&mut app, 80, 16).backend());
}
