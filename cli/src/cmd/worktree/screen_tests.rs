//! `WorktreeScreen`: cells, colors, options, review, and `insta` snapshots.

use std::path::PathBuf;

use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier};

use super::*;
use crate::execute::{ActionOutcome, ItemReport};
use crate::model::worktree::AheadBehind;
use crate::sys::gh::{PrState, PullRequest};
use crate::sys::git::{ChangedFile, CommitInfo};
use crate::sys::neon::NeonBranch;
use crate::tui::app::{App, Effect, Mode};
use crate::tui::theme::Theme;

const LONG: &str = "feature/an-extremely-long-branch-name-that-keeps-going-on-ok";
const ROOT: &str = "/Users/dev/progenes/phoenix";

fn sha(c: char) -> String {
    std::iter::repeat_n(c, 40).collect()
}

fn neon(name: &str) -> NeonLink {
    NeonLink::Exists {
        branch: NeonBranch {
            id: format!("br-{}", name.replace('/', "-")),
            name: format!("preview/{name}"),
            parent_id: Some("br-main".into()),
            default: false,
            protected: false,
            state: "ready".into(),
            created_at: None,
            updated_at: None,
        },
    }
}

fn pr(number: u64, state: PrState, head: &str) -> PrLookup {
    PrLookup::Found(PullRequest {
        number,
        state,
        head_oid: head.to_owned(),
        updated_at: "2026-12-01T00:00:00Z".into(),
        url: format!("https://github.com/progenes/phoenix/pull/{number}"),
        title: "t".into(),
    })
}

fn row(id: usize, branch: Option<&str>, dir: &str, risks: &[Risk]) -> WorktreeRow {
    let head = sha(char::from(b'a' + u8::try_from(id).unwrap()));
    WorktreeRow {
        id,
        path: if dir.is_empty() {
            PathBuf::from(ROOT)
        } else {
            PathBuf::from(format!("{ROOT}/.worktrees/{dir}"))
        },
        branch: branch.map(Into::into),
        head: Some(head.clone()),
        files: FileStatus::Clean,
        ahead_behind: Some(AheadBehind {
            ahead: 0,
            behind: 0,
        }),
        last_commit: Some(CommitInfo {
            sha: head,
            unix_time: 1_797_292_800 - i64::try_from(id).unwrap() * 86_400,
            subject: format!("commit on {}", branch.unwrap_or("detached")),
        }),
        locked: None,
        prunable: None,
        is_primary: risks.contains(&Risk::Primary),
        is_current: risks.contains(&Risk::Current),
        is_default_branch: risks.contains(&Risk::DefaultBranch),
        branch_merged: branch.map(|_| true),
        pr: PrLookup::None,
        neon: branch.map_or(NeonLink::NoBranch, |b| NeonLink::Missing {
            name: format!("preview/{b}"),
        }),
        risks: risks.iter().copied().collect(),
    }
}

fn dirty_files(n: usize) -> FileStatus {
    FileStatus::Dirty(
        (0..n)
            .map(|i| ChangedFile {
                code: if i % 3 == 0 { "??" } else { " M" }.into(),
                path: format!("src/file_{i:02}.ts").into(),
                orig_path: None,
            })
            .collect(),
    )
}

/// 0 primary, 1 current, 2 safe, 3 long dirty, 4 locked, 5 prunable,
/// 6 detached, 7 merged* (squash, head differs), 8 master (default branch).
fn inventory() -> WorktreeInventory {
    use Risk::*;
    let mut rows = vec![
        row(0, Some("main"), "", &[DefaultBranch, Primary]),
        row(
            1,
            Some("feat/current-work"),
            "current",
            &[Unmerged, Current],
        ),
        row(2, Some("chore/deps"), "deps", &[]),
        row(3, Some(LONG), "long", &[Unmerged, Dirty]),
        row(4, Some("locked"), "locked", &[Unmerged, Locked]),
        row(5, Some("gone"), "gone", &[Prunable]),
        row(6, None, "detached", &[Unmerged]),
        row(7, Some("fix/squash"), "squash", &[Unmerged]),
        row(8, Some("master"), "master", &[Unmerged, DefaultBranch]),
    ];
    rows[1].neon = neon("feat/current-work");
    rows[2].pr = pr(130, PrState::Merged, &sha('c'));
    rows[2].neon = neon("chore/deps");
    rows[3].files = dirty_files(12);
    rows[3].ahead_behind = Some(AheadBehind {
        ahead: 3,
        behind: 1,
    });
    rows[3].pr = pr(128, PrState::Open, &sha('d'));
    rows[3].branch_merged = Some(false);
    rows[3].neon = neon(LONG);
    rows[4].locked = Some("on usb".into());
    rows[4].ahead_behind = None;
    rows[5].prunable = Some("gitdir file points to non-existent location".into());
    rows[5].files = FileStatus::Unreadable;
    rows[5].ahead_behind = None;
    rows[5].pr = pr(99, PrState::Merged, &sha('f'));
    rows[5].neon = neon("gone");
    rows[6].ahead_behind = None;
    rows[6].pr = PrLookup::Unknown;
    rows[7].pr = pr(77, PrState::Merged, &sha('0'));
    rows[7].branch_merged = Some(false);
    rows[7].neon = neon("fix/squash");
    WorktreeInventory {
        rows,
        primary: PathBuf::from(ROOT),
        default_branch: Some("main".into()),
        warnings: Vec::new(),
    }
}

fn screen() -> WorktreeScreen {
    WorktreeScreen::new(inventory(), false)
}

fn app() -> App<WorktreeScreen> {
    let inv = inventory();
    let rows = inv.rows.clone();
    App::new(WorktreeScreen::new(inv, false), rows, Theme::new(true))
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn press(app: &mut App<WorktreeScreen>, codes: &[KeyCode]) -> Effect {
    let mut last = Effect::Continue;
    for &code in codes {
        last = app.handle_key(key(code));
    }
    last
}

fn type_text(app: &mut App<WorktreeScreen>, text: &str) {
    for c in text.chars() {
        app.handle_key(key(KeyCode::Char(c)));
    }
}

/// Moves the cursor to row `id` (no filter: visible index = id) and selects it.
fn select(app: &mut App<WorktreeScreen>, ids: &[usize]) {
    for &id in ids {
        press(app, &[KeyCode::Char('g')]);
        for _ in 0..id {
            press(app, &[KeyCode::Char('j')]);
        }
        press(app, &[KeyCode::Char(' ')]);
    }
}

fn draw(app: &mut App<WorktreeScreen>, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();
    terminal
}

fn text(lines: &[Line<'_>]) -> String {
    lines_text(lines)
}

fn review_for(ids: &[usize]) -> (Review, Plan) {
    let mut screen = screen();
    let inv = inventory();
    let rows: Vec<&WorktreeRow> = ids.iter().map(|&id| &inv.rows[id]).collect();
    let review = screen.review(&rows).unwrap();
    (review, screen.take_plan().unwrap())
}

// ---- cells and colors ----------------------------------------------------

#[test]
fn cells_follow_list_output_and_color_by_most_severe_risk() {
    let inv = inventory();
    let risk = |id: usize| inv.rows[id].cells()[5].clone();
    assert_eq!(risk(0).text, "blocked");
    assert_eq!(risk(0).style, Style::new(), "primary: dimmed by the table");
    assert_eq!(risk(2).text, "safe");
    assert_eq!(risk(2).style.fg, Some(Color::Green));
    assert_eq!(risk(7).style.fg, Some(Color::Yellow));
    assert_eq!(risk(8).text, "unmerged,default-branch");
    assert_eq!(risk(8).style.fg, Some(Color::Yellow));
    assert_eq!(risk(3).text, "unmerged,dirty");
    assert_eq!(risk(3).style.fg, Some(Color::Red));
    assert_eq!(risk(4).style.fg, Some(Color::Red));
    assert_eq!(risk(1).style.fg, Some(Color::Red));
    assert!(risk(5).style.add_modifier.contains(Modifier::DIM));
    assert_eq!(risk(5).style.fg, None);
    for r in &inv.rows {
        let cells: Vec<String> = r.cells().into_iter().map(|c| c.text).collect();
        assert_eq!(cells, worktree_cells(r), "same text as --list");
        assert_eq!(cells.len(), COLUMNS.len());
    }
    assert_eq!(
        inv.rows[0].selectable(),
        Err("primary checkout cannot be removed".to_owned())
    );
    assert!(inv.rows[3].selectable().is_ok());
}

#[test]
fn detail_lists_files_pr_neon_lock_risks_and_options() {
    let s = screen();
    let inv = inventory();
    let long = text(&s.detail(&inv.rows[3]));
    for needle in [
        LONG,
        "path:     /Users/dev/progenes/phoenix/.worktrees/long",
        "HEAD:     ddddddd",
        "files:    12 changed",
        "?? src/file_00.ts",
        "…and 2 more",
        "upstream: 3 ahead, 1 behind",
        "PR:       #128 open https://github.com/progenes/phoenix/pull/128",
        "Neon:     preview/feature/an-extremely",
        "dirty: 12 changed or untracked file(s) will be lost",
        "[x] Delete local branch",
        "[x] Delete Neon branch",
    ] {
        assert!(long.contains(needle), "missing {needle:?} in:\n{long}");
    }
    let squash = text(&s.detail(&inv.rows[7]));
    assert!(
        squash.contains("merged*: PR head 0000000 ≠ local HEAD hhhhhhh"),
        "{squash}"
    );
    let locked = text(&s.detail(&inv.rows[4]));
    assert!(locked.contains("locked:   on usb"), "{locked}");
    assert!(
        locked.contains("[ ] Delete Neon branch (no Neon branch preview/locked)"),
        "{locked}"
    );
    let primary = text(&s.detail(&inv.rows[0]));
    assert!(
        primary.contains("blocked: primary checkout cannot be removed"),
        "{primary}"
    );
    assert!(!primary.contains("options"), "{primary}");
}

// ---- options ---------------------------------------------------------------

#[test]
fn options_are_checked_by_default_and_disabled_with_a_reason() {
    let s = screen();
    let inv = inventory();
    let items = |id: usize| s.options(&inv.rows[id]).unwrap().items().to_vec();

    let long = items(3);
    assert_eq!(long[0].label, "Delete local branch");
    assert!(long[0].checked && long[0].disabled.is_none());
    assert!(long[1].checked && long[1].disabled.is_none());

    let detached = items(6);
    assert_eq!(
        detached[0].disabled.as_deref(),
        Some("detached HEAD: no branch")
    );
    assert_eq!(
        detached[1].disabled.as_deref(),
        Some("detached HEAD: no branch")
    );
    assert!(!detached[0].checked);

    let master = items(8);
    assert_eq!(
        master[0].disabled.as_deref(),
        Some("master is the default branch")
    );
    assert_eq!(
        master[1].disabled.as_deref(),
        Some("no Neon branch preview/master")
    );

    assert_eq!(
        items(4)[1].disabled.as_deref(),
        Some("no Neon branch preview/locked")
    );
    assert!(s.options(&inv.rows[0]).is_none(), "primary has no options");

    // Neon not configured / unknown / protected; branch checked out elsewhere.
    let mut inv2 = inventory();
    inv2.rows[2].neon = NeonLink::NotConfigured;
    inv2.rows[4].neon = NeonLink::Unknown {
        error: "timeout".into(),
    };
    if let NeonLink::Exists { branch } = &mut inv2.rows[7].neon {
        branch.protected = true;
    }
    inv2.rows[8].branch = Some("chore/deps".into());
    inv2.rows[8].is_default_branch = false;
    let s2 = WorktreeScreen::new(inv2.clone(), false);
    let reason = |id: usize, i: usize| {
        s2.options(&inv2.rows[id]).unwrap().items()[i]
            .disabled
            .clone()
    };
    assert_eq!(reason(2, 1).as_deref(), Some("Neon is not configured"));
    assert_eq!(reason(4, 1).as_deref(), Some("Neon branches unknown"));
    assert_eq!(
        reason(7, 1).as_deref(),
        Some("default or protected Neon branch")
    );
    assert_eq!(
        reason(2, 0).as_deref(),
        Some("also checked out in /Users/dev/progenes/phoenix/.worktrees/master")
    );
}

#[test]
fn applied_options_are_stored_per_row_and_used_by_the_plan() {
    let mut app = app();
    // Row 3: uncheck "Delete Neon branch".
    press(
        &mut app,
        &[
            KeyCode::Char('j'),
            KeyCode::Char('j'),
            KeyCode::Char('j'),
            KeyCode::Char('o'),
        ],
    );
    assert!(matches!(app.mode(), Mode::Options { row_id: 3, .. }));
    press(
        &mut app,
        &[KeyCode::Down, KeyCode::Char(' '), KeyCode::Enter],
    );
    assert_eq!(
        app.screen.row_options(3),
        RowOptions {
            delete_branch: true,
            delete_neon: false
        }
    );
    assert_eq!(app.screen.row_options(2), RowOptions::default());
    // Disabled items keep the default: row 4 Neon (missing) stays true.
    press(
        &mut app,
        &[KeyCode::Char('j'), KeyCode::Char('o'), KeyCode::Enter],
    );
    assert_eq!(app.screen.row_options(4), RowOptions::default());

    press(&mut app, &[KeyCode::Char('k'), KeyCode::Char(' ')]);
    press(&mut app, &[KeyCode::Enter]);
    let plan = app.screen.plan().unwrap();
    assert_eq!(
        plan.items[0].actions,
        [
            Action::RemoveWorktree {
                path: inventory().rows[3].path.clone(),
                force: 1
            },
            Action::DeleteBranch {
                name: LONG.into(),
                force: true
            },
        ],
        "no Neon deletion"
    );
}

// ---- review --------------------------------------------------------------

#[test]
fn review_of_a_mixed_selection_lists_everything() {
    // safe + dirty + locked + current + prunable.
    let (review, plan) = review_for(&[2, 3, 4, 1, 5]);
    assert_eq!(review.title, "Remove 5 worktrees");
    assert_eq!(
        review.confirm,
        ConfirmKind::Phrase("remove current".into()),
        "most severe risk"
    );
    let ids: Vec<usize> = plan.items.iter().map(|i| i.row.id).collect();
    assert_eq!(ids, [2, 3, 4, 5, 1], "current worktree last");
    let body = text(&review.body);
    for needle in [
        "• chore/deps  [safe]",
        "git worktree remove /Users/dev/progenes/phoenix/.worktrees/deps",
        "git branch -d chore/deps",
        "neon branches delete br-chore-deps (preview/chore/deps)",
        "git worktree remove --force /Users/dev/progenes/phoenix/.worktrees/long  (discards changes)",
        &format!("git branch -D {LONG}  (not merged into the default branch)"),
        "⚠ dirty: 12 changed or untracked file(s) will be lost (--force)",
        "?? src/file_00.ts",
        "…and 7 more",
        "git worktree remove --force --force /Users/dev/progenes/phoenix/.worktrees/locked  (overrides the lock, discards changes)",
        "- locked: locked (on usb): the lock is overridden (--force --force)",
        "keep Neon branch: no Neon branch preview/locked",
        "- prunable: directory already gone: only git's record is removed",
        "⚠ current: your shell is in this worktree: it will be left in a deleted directory",
        "Risks: prunable, unmerged, dirty, locked, current\n⚠ The current worktree is removed: your shell will be left in a deleted directory",
        "⚠ 12 changed or untracked file(s) will be lost in 1 worktree(s).\n",
    ] {
        assert!(body.contains(needle), "missing {needle:?} in:\n{body}");
    }
}

#[test]
fn confirmation_is_the_phrase_of_the_most_severe_risk() {
    let cases: [(&[usize], ConfirmKind); 7] = [
        (&[2], ConfirmKind::YesNo),
        (&[5], ConfirmKind::YesNo),
        (&[2, 5, 7], ConfirmKind::Phrase("remove unmerged".into())),
        (&[7, 8], ConfirmKind::Phrase("remove default".into())),
        (&[3, 8], ConfirmKind::Phrase("discard changes".into())),
        (&[3, 4], ConfirmKind::Phrase("remove locked".into())),
        (&[4, 1], ConfirmKind::Phrase("remove current".into())),
    ];
    for (ids, expected) in cases {
        assert_eq!(review_for(ids).0.confirm, expected, "{ids:?}");
    }
}

#[test]
fn reviewing_nothing_removable_is_refused() {
    let mut s = screen();
    let inv = inventory();
    let err = s.review(&[&inv.rows[0]]).unwrap_err();
    assert!(err.contains("Nothing to do"), "{err}");
    assert!(s.plan().is_none());
}

#[test]
fn dry_run_titles_and_plan_text() {
    let mut s = WorktreeScreen::new(inventory(), true);
    let inv = inventory();
    let review = s.review(&[&inv.rows[2]]).unwrap();
    assert_eq!(review.title, "Dry run: remove 1 worktree");
    assert!(
        s.title()
            .starts_with("worktree cleanup (dry run) · phoenix")
    );
    let plain = plan_text(s.plan().unwrap(), 4);
    assert!(
        plain.starts_with(
            "Risks: none (safe)\nUp to 4 removals in parallel (--jobs 4); local branch and Neon deletions run one at a time.\n\n• chore/deps  [safe]\n"
        ),
        "{plain}"
    );
}

#[test]
fn summary_counts_branches_and_neon() {
    let path = PathBuf::from("/x");
    let report = Report {
        removed: 2,
        failed: 1,
        not_run: 1,
        details: vec![ItemReport {
            id: 1,
            path: path.clone(),
            refused: None,
            actions: vec![
                (
                    Action::RemoveWorktree { path, force: 0 },
                    ActionOutcome::Done,
                ),
                (
                    Action::DeleteBranch {
                        name: "a".into(),
                        force: false,
                    },
                    ActionOutcome::Done,
                ),
                (
                    Action::DeleteNeonBranch {
                        id: "br".into(),
                        name: "n".into(),
                    },
                    ActionOutcome::Failed("boom".into()),
                ),
            ],
        }],
    };
    assert_eq!(
        summary(&report),
        "2 removed, 1 failed · local branches deleted: 1 · Neon branches deleted: 0 · 1 not run (interrupted)"
    );
}

// ---- snapshots -------------------------------------------------------------

/// Cursor on the long dirty row, rows 2 and 4 selected.
fn browsing() -> App<WorktreeScreen> {
    let mut app = app();
    select(&mut app, &[2, 4]);
    press(
        &mut app,
        &[
            KeyCode::Char('g'),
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
fn snapshot_options_80() {
    let mut app = browsing();
    press(
        &mut app,
        &[KeyCode::Char('o'), KeyCode::Down, KeyCode::Char(' ')],
    );
    assert_snapshot!(draw(&mut app, 80, 24).backend());
}

#[test]
fn snapshot_review_phrase_80() {
    let mut app = browsing();
    press(&mut app, &[KeyCode::Char(' '), KeyCode::Enter]);
    assert!(matches!(app.mode(), Mode::Confirm(_)));
    type_text(&mut app, "remove lo");
    assert_snapshot!(draw(&mut app, 80, 40).backend());
}

#[test]
fn snapshot_review_phrase_160() {
    let mut app = browsing();
    press(&mut app, &[KeyCode::Char(' '), KeyCode::Enter]);
    assert_snapshot!(draw(&mut app, 160, 40).backend());
}

#[test]
fn snapshot_done_80() {
    let mut app = browsing();
    press(&mut app, &[KeyCode::Enter]);
    type_text(&mut app, "remove locked");
    assert!(matches!(app.handle_key(key(KeyCode::Enter)), Effect::Confirmed(ids) if ids == [2, 4]));
    let deps = inventory().rows[2].path.clone();
    let locked = inventory().rows[4].path.clone();
    let events = [
        Event::ItemStarted {
            id: 2,
            path: deps.clone(),
        },
        Event::ActionDone {
            id: 2,
            action: Action::RemoveWorktree {
                path: deps,
                force: 0,
            },
        },
        Event::ActionDone {
            id: 2,
            action: Action::DeleteBranch {
                name: "chore/deps".into(),
                force: false,
            },
        },
        Event::ActionDone {
            id: 2,
            action: Action::DeleteNeonBranch {
                id: "br-chore-deps".into(),
                name: "preview/chore/deps".into(),
            },
        },
        Event::ItemStarted {
            id: 4,
            path: locked.clone(),
        },
        Event::ActionFailed {
            id: 4,
            action: Action::RemoveWorktree {
                path: locked.clone(),
                force: 2,
            },
            error: "fatal: cannot remove a locked working tree".into(),
        },
        Event::ActionSkipped {
            id: 4,
            action: Action::DeleteBranch {
                name: "locked".into(),
                force: false,
            },
            reason: "not run: the worktree was not removed".into(),
        },
    ];
    for event in &events {
        for line in event_lines(event) {
            app.push_log(line);
        }
    }
    let summary = "1 removed, 1 failed · local branches deleted: 1 · Neon branches deleted: 1";
    app.push_log(Line::raw(""));
    app.push_log(Line::raw(summary));
    app.finish(summary);
    assert_snapshot!(draw(&mut app, 80, 16).backend());
}

// ---- status table (parallel run) -----------------------------------------

fn status_events(plan: &Plan) -> Vec<Event> {
    let item = |id: usize| plan.items.iter().find(|i| i.row.id == id).unwrap();
    let path = |id: usize| item(id).row.path.clone();
    let action = |id: usize, n: usize| item(id).actions[n].clone();
    vec![
        Event::ItemStarted {
            id: 2,
            path: path(2),
        },
        Event::ItemStarted {
            id: 3,
            path: path(3),
        },
        Event::ItemStarted {
            id: 4,
            path: path(4),
        },
        Event::ActionStarted {
            id: 2,
            action: action(2, 0),
        },
        Event::ActionDone {
            id: 2,
            action: action(2, 0),
        },
        Event::Refused {
            id: 4,
            reason: "HEAD changed (aaaaaaa → bbbbbbb)".into(),
        },
        Event::ItemFinished { id: 4, ok: false },
        Event::ItemStarted {
            id: 5,
            path: path(5),
        },
        Event::ActionDone {
            id: 5,
            action: action(5, 0),
        },
        Event::ItemFinished { id: 5, ok: true },
        Event::ItemStarted {
            id: 7,
            path: path(7),
        },
        Event::ActionDone {
            id: 7,
            action: action(7, 0),
        },
        Event::ActionStarted {
            id: 7,
            action: action(7, 1),
        },
        Event::ActionDone {
            id: 7,
            action: action(7, 1),
        },
        Event::ActionStarted {
            id: 7,
            action: action(7, 2),
        },
        Event::Retrying {
            id: 7,
            action: action(7, 2),
            attempt: 2,
            max: 5,
            delay: std::time::Duration::from_secs(1),
            error: "`neon` failed with exit code 1: 423 Locked".into(),
        },
        Event::ActionStarted {
            id: 2,
            action: action(2, 1),
        },
    ]
}

fn status_app(table: &super::super::status::StatusTable) -> App<WorktreeScreen> {
    let mut app = app();
    app.start_running("Removing 6 worktrees…");
    app.replace_log(
        format!("Removing 6 worktrees · {}", table.header()),
        table.lines(),
    );
    app
}

#[test]
fn status_table_tracks_each_item_in_plan_order() {
    use super::super::status::{ItemState, StatusTable};
    let (_, plan) = review_for(&[1, 2, 3, 4, 5, 7]);
    let mut table = StatusTable::new(&plan, std::path::Path::new(ROOT));
    assert_eq!(table.header(), "0/6 done");
    for event in status_events(&plan) {
        table.apply(&event);
    }
    assert_eq!(table.state(2), Some(&ItemState::DeletingBranch));
    assert_eq!(table.state(3), Some(&ItemState::Removing));
    assert_eq!(
        table.state(4),
        Some(&ItemState::Refused(
            "HEAD changed (aaaaaaa → bbbbbbb)".into()
        ))
    );
    assert_eq!(table.state(5), Some(&ItemState::Done));
    assert_eq!(
        table.state(7),
        Some(&ItemState::RetryingNeon { attempt: 2, max: 5 })
    );
    assert_eq!(table.state(1), Some(&ItemState::Pending));
    assert_eq!(table.header(), "2/6 done · 3 running");
    let text = lines_text(&table.lines());
    let order: Vec<&str> = text
        .lines()
        .skip(1)
        .map(|l| l.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(
        order,
        [
            "chore/deps",
            "feature/an-extremely-long-branc…",
            "locked",
            "gone",
            "fix/squash",
            "feat/current-work"
        ]
    );
    let styles: Vec<_> = table.lines()[1..]
        .iter()
        .map(|l| l.spans[1].style.fg)
        .collect();
    assert_eq!(
        styles,
        [
            Some(Color::Yellow),
            Some(Color::Yellow),
            Some(Color::Red),
            Some(Color::Green),
            Some(Color::Yellow),
            None
        ]
    );
}

#[test]
fn snapshot_status_table_running_80() {
    use super::super::status::StatusTable;
    let (_, plan) = review_for(&[1, 2, 3, 4, 5, 7]);
    let mut table = StatusTable::new(&plan, std::path::Path::new(ROOT));
    for event in status_events(&plan) {
        table.apply(&event);
    }
    let mut app = status_app(&table);
    assert_snapshot!(draw(&mut app, 80, 14).backend());
}

#[test]
fn snapshot_status_table_done_80() {
    use super::super::status::StatusTable;
    let (_, plan) = review_for(&[1, 2, 3, 4, 5, 7]);
    let mut table = StatusTable::new(&plan, std::path::Path::new(ROOT));
    let mut events = status_events(&plan);
    let item3 = plan.items.iter().find(|i| i.row.id == 3).unwrap();
    events.extend([
        Event::ActionDone {
            id: 2,
            action: plan.items.iter().find(|i| i.row.id == 2).unwrap().actions[1].clone(),
        },
        Event::ItemFinished { id: 2, ok: true },
        Event::ActionFailed {
            id: 3,
            action: item3.actions[0].clone(),
            error: format!(
                "`git -C {ROOT} worktree remove --force {}` failed with exit code 128: fatal: '{}' contains modified or untracked files, use --force to delete it",
                item3.row.path.display(),
                item3.row.path.display()
            ),
        },
        Event::ItemFinished { id: 3, ok: false },
        Event::ItemFinished { id: 7, ok: true },
    ]);
    for event in &events {
        table.apply(event);
    }
    let report = Report {
        removed: 3,
        failed: 2,
        details: [2, 3, 4, 5, 7]
            .iter()
            .map(|&id| ItemReport {
                id,
                path: PathBuf::new(),
                refused: None,
                actions: Vec::new(),
            })
            .collect(),
        not_run: 1,
    };
    table.finish(&report);
    assert_eq!(table.header(), "6/6 done");
    let mut app = status_app(&table);
    let summary = "3 removed, 2 failed · local branches deleted: 2 · Neon branches deleted: 1 · 1 not run (interrupted)";
    app.push_log(Line::raw(""));
    app.push_log(Line::raw(summary));
    app.finish(summary);
    assert_snapshot!(draw(&mut app, 80, 14).backend());
}

#[test]
fn report_lines_follow_plan_order_and_list_items_not_run() {
    let (_, plan) = review_for(&[2, 5]);
    let report = Report {
        removed: 1,
        failed: 0,
        details: vec![ItemReport {
            id: 2,
            path: plan.items[0].row.path.clone(),
            refused: None,
            actions: plan.items[0]
                .actions
                .iter()
                .map(|a| (a.clone(), ActionOutcome::Done))
                .collect(),
        }],
        not_run: 1,
    };
    let text = lines_text(&report_lines(&plan, &report));
    assert_eq!(
        text,
        format!(
            "▸ {ROOT}/.worktrees/deps\n  ✓ git worktree remove {ROOT}/.worktrees/deps\n  ✓ git branch -d chore/deps\n  ✓ neon branches delete br-chore-deps (preview/chore/deps)\n▸ {ROOT}/.worktrees/gone\n  - not run (interrupted)\n"
        )
    );
}

#[test]
fn review_mentions_the_jobs() {
    let (review, plan) = review_for(&[2]);
    assert!(
        text(&review.body).contains("Up to 4 removals in parallel (--jobs 4)"),
        "{}",
        text(&review.body)
    );
    assert!(plan_text(&plan, 1).contains("One removal at a time (--jobs 1)."));
}
