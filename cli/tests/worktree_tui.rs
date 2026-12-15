//! `worktree cleanup` interactive flow end to end: real temporary
//! repositories, `gh`/`neon` scripted, the TUI driven by `ScriptedUi` keys.

mod common;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use clap::Parser as _;
use common::{MixedRunner, TestRepo};
use progenes_cli::cmd::interactive::ScriptedUi;
use progenes_cli::config::Config;
use progenes_cli::model::worktree::scan_worktrees;
use progenes_cli::sys::exec::Output;
use progenes_cli::tui::keymap::Keymap;
use progenes_cli::{Cli, Context, Status};
use ratatui::crossterm::event::KeyCode;

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;

fn config() -> Config {
    Config::from_vars([("NEON_PROJECT_ID", "proj")])
}

fn neon_json(names: &[&str]) -> String {
    let branches: Vec<_> = std::iter::once(serde_json::json!({
        "id": "br-main", "name": "main", "default": true, "current_state": "ready"
    }))
    .chain(names.iter().map(|n| {
        serde_json::json!({
            "id": format!("br-{}", n.replace('/', "-")), "name": n, "current_state": "ready"
        })
    }))
    .collect();
    serde_json::Value::Array(branches).to_string()
}

struct Fixture {
    t: TestRepo,
    clean: PathBuf,
    dirty: PathBuf,
    locked: PathBuf,
    gone: PathBuf,
    runner: MixedRunner,
}

/// main + `feat/clean`, `dirty` (one untracked file), `locked`, `gone`
/// (directory deleted). GitHub down (PRs unknown → unmerged), Neon branches
/// for every worktree, `neon branches delete` succeeds.
fn fixture() -> Fixture {
    fixture_with(|_| {})
}

/// [`fixture`], with `setup` registering runner rules first (first match wins).
fn fixture_with(setup: impl FnOnce(&MixedRunner)) -> Fixture {
    let t = TestRepo::new();
    let clean = t.add_worktree("feat/clean", "clean");
    let dirty = t.add_worktree("dirty", "dirty");
    std::fs::write(dirty.join("untracked"), "x").unwrap();
    let locked = t.add_worktree("locked", "locked");
    t.git([
        OsStr::new("worktree"),
        OsStr::new("lock"),
        OsStr::new("--reason"),
        OsStr::new("on usb"),
        locked.as_os_str(),
    ]);
    let gone = t.add_worktree("gone", "gone");
    std::fs::remove_dir_all(&gone).unwrap();
    let runner = MixedRunner::new();
    setup(&runner);
    runner.github_down();
    runner.neon_branches(&neon_json(&[
        "preview/feat/clean",
        "preview/dirty",
        "preview/locked",
        "preview/gone",
    ]));
    runner
        .fake
        .on_prefix(["neon", "branches", "delete"], Output::ok(""));
    Fixture {
        t,
        clean,
        dirty,
        locked,
        gone,
        runner,
    }
}

/// Row id (= visible index without filter) of each path, scanned from `cwd`.
fn ids(f: &Fixture, cwd: &Path, paths: &[&Path]) -> Vec<usize> {
    let inv = scan_worktrees(&f.runner, cwd, &config()).unwrap();
    paths
        .iter()
        .map(|p| inv.rows.iter().find(|r| r.path == *p).unwrap().id)
        .collect()
}

/// Goes to each row (`g` then `j`s) and selects it with Space.
fn select(mut ui: ScriptedUi, ids: &[usize]) -> ScriptedUi {
    for &id in ids {
        ui = ui
            .key(KeyCode::Char('g'))
            .repeat(KeyCode::Char('j'), id)
            .key(KeyCode::Char(' '));
    }
    ui
}

fn run(
    f: &Fixture,
    cwd: &Path,
    argv: &[&str],
    ui: &mut ScriptedUi,
) -> (anyhow::Result<Status>, String, String) {
    let cli = Cli::try_parse_from(argv).unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let result = {
        let mut ctx = Context {
            runner: &f.runner,
            cwd: cwd.to_path_buf(),
            config: config(),
            out: &mut out,
            err: &mut err,
            ui,
        };
        progenes_cli::run_with(&cli, &mut ctx)
    };
    (
        result,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

const CLEANUP: &[&str] = &["progenes", "worktree", "cleanup"];
const DRY_RUN: &[&str] = &["progenes", "worktree", "cleanup", "--dry-run"];

fn neon_deletes(f: &Fixture) -> Vec<String> {
    f.runner
        .fake
        .call_lines()
        .into_iter()
        .filter(|l| l.starts_with("neon branches delete"))
        .collect()
}

#[test]
fn removes_selected_dirty_and_locked_worktrees_with_their_branches() {
    let f = fixture();
    let t = &f.t;
    let ids = ids(&f, &t.repo, &[&f.dirty, &f.locked]);
    let mut ui = select(ScriptedUi::new(100, 30), &ids)
        .key(KeyCode::Enter)
        .text("remove locked")
        .key(KeyCode::Enter)
        .key(KeyCode::Char('q'));
    let (result, out, _) = run(&f, &t.repo, CLEANUP, &mut ui);
    assert_eq!(result.unwrap(), Status::Success);
    assert_eq!(ui.remaining(), 0);
    assert_eq!(ui.opened, 1);

    assert!(!t.has_worktree(&f.dirty));
    assert!(!t.has_worktree(&f.locked));
    assert!(!f.dirty.exists(), "dirty files discarded");
    assert!(t.has_worktree(&f.clean));
    assert!(!t.has_branch("dirty"));
    assert!(!t.has_branch("locked"));
    assert!(t.has_branch("feat/clean"));
    // Removed in parallel (--jobs 4 by default): completion order varies.
    let mut deletes = neon_deletes(&f);
    deletes.sort();
    assert_eq!(
        deletes,
        [
            "neon branches delete br-preview-dirty --project-id proj",
            "neon branches delete br-preview-locked --project-id proj",
        ]
    );
    f.runner.fake.assert_no_unexpected();

    let summary = "2 removed, 0 failed · local branches deleted: 2 · Neon branches deleted: 2";
    assert!(ui.last_frame().unwrap().contains(summary), "Done screen");
    assert!(out.ends_with(&format!("{summary}\n\n")), "{out}");
    assert!(
        out.contains("✓ git worktree remove --force --force"),
        "{out}"
    );
}

#[test]
fn bepo_keymap_navigates_with_s_and_types_r_in_the_phrase() {
    let f = fixture();
    let t = &f.t;
    let ids = ids(&f, &t.repo, &[&f.dirty, &f.locked]);
    let mut ui = ScriptedUi::new(100, 30).with_keymap(Keymap::Bepo);
    for &id in &ids {
        ui = ui
            .key(KeyCode::Char('g'))
            .repeat(KeyCode::Char('s'), id)
            .key(KeyCode::Char(' '));
    }
    let mut ui = ui
        .key(KeyCode::Char('?'))
        .key(KeyCode::Char('x'))
        .key(KeyCode::Enter)
        .text("remove locked")
        .key(KeyCode::Enter)
        .key(KeyCode::Char('r'))
        .key(KeyCode::Char('q'));
    let (result, _, _) = run(&f, &t.repo, CLEANUP, &mut ui);
    assert_eq!(result.unwrap(), Status::Success);
    assert_eq!(ui.remaining(), 0);
    assert!(!t.has_worktree(&f.dirty) && !t.has_worktree(&f.locked));
    assert!(t.has_worktree(&f.clean));
    assert!(
        ui.frames.iter().any(|frame| frame.contains("Layout: bépo")),
        "help shows the layout"
    );
    // The scripted UI never runs the layout detection.
    f.runner.fake.assert_no_unexpected();
    assert!(
        !f.runner
            .fake
            .call_lines()
            .iter()
            .any(|l| l.starts_with("defaults") || l.starts_with("setxkbmap"))
    );
}

#[test]
fn removes_dirty_locked_prunable_and_current_worktrees() {
    let f = fixture();
    let t = &f.t;
    // Run from inside the clean worktree: it is the current one.
    let ids = ids(&f, &f.clean, &[&f.dirty, &f.locked, &f.gone, &f.clean]);
    let mut ui = select(ScriptedUi::new(120, 40), &ids)
        .key(KeyCode::Enter)
        .text("remove current")
        .key(KeyCode::Enter)
        .key(KeyCode::Enter);
    let (result, out, _) = run(&f, &f.clean, CLEANUP, &mut ui);
    assert_eq!(result.unwrap(), Status::Success, "{out}");
    let review = ui
        .frames
        .iter()
        .find(|frame| frame.contains("Type \"remove current\""))
        .expect("review dialog shown");
    assert!(
        review.contains("⚠ The current worktree is removed"),
        "{review}"
    );
    for path in [&f.dirty, &f.locked, &f.gone, &f.clean] {
        assert!(!t.has_worktree(path), "{} still listed", path.display());
    }
    for branch in ["dirty", "locked", "gone", "feat/clean"] {
        assert!(!t.has_branch(branch), "{branch} still exists");
    }
    assert_eq!(neon_deletes(&f).len(), 4);
    assert!(
        out.contains("4 removed, 0 failed · local branches deleted: 4 · Neon branches deleted: 4"),
        "{out}"
    );
}

#[test]
fn unchecking_delete_neon_branch_keeps_it() {
    let f = fixture();
    let t = &f.t;
    let ids = ids(&f, &t.repo, &[&f.dirty, &f.locked]);
    let mut ui = select(ScriptedUi::new(100, 30), &ids)
        // Options of the locked row (cursor is on it): uncheck Neon.
        .key(KeyCode::Char('o'))
        .key(KeyCode::Down)
        .key(KeyCode::Char(' '))
        .key(KeyCode::Enter)
        .key(KeyCode::Enter)
        .text("remove locked")
        .key(KeyCode::Enter)
        .key(KeyCode::Esc);
    let (result, out, _) = run(&f, &t.repo, CLEANUP, &mut ui);
    assert_eq!(result.unwrap(), Status::Success);
    assert!(!t.has_worktree(&f.locked));
    assert!(!t.has_branch("locked"), "local branch still deleted");
    assert_eq!(
        neon_deletes(&f),
        ["neon branches delete br-preview-dirty --project-id proj"]
    );
    assert!(out.contains("Neon branches deleted: 1"), "{out}");
}

#[test]
fn dry_run_prints_the_plan_and_changes_nothing() {
    let f = fixture();
    let t = &f.t;
    let ids = ids(&f, &t.repo, &[&f.dirty, &f.locked]);
    let mut ui = select(ScriptedUi::new(100, 30), &ids)
        .key(KeyCode::Enter)
        .text("remove locked")
        .key(KeyCode::Enter);
    let (result, out, _) = run(&f, &t.repo, DRY_RUN, &mut ui);
    assert_eq!(result.unwrap(), Status::Success);
    assert_eq!(ui.remaining(), 0);
    assert!(
        ui.frames[0].starts_with("worktree cleanup (dry run)"),
        "{}",
        ui.frames[0]
    );
    assert!(out.starts_with("Dry run: nothing was changed."), "{out}");
    let locked = f.locked.to_string_lossy();
    for needle in [
        format!("git worktree remove --force --force {locked}"),
        // No origin/HEAD and GitHub down: merge state unknown → -D.
        "git branch -D locked  (not merged into the default branch)".to_owned(),
        "neon branches delete br-preview-locked (preview/locked)".to_owned(),
        "⚠ 1 changed or untracked file(s) will be lost in 1 worktree(s).".to_owned(),
    ] {
        assert!(out.contains(&needle), "missing {needle:?} in:\n{out}");
    }
    assert!(t.has_worktree(&f.dirty) && t.has_worktree(&f.locked));
    assert!(f.dirty.join("untracked").exists());
    assert!(t.has_branch("dirty") && t.has_branch("locked"));
    assert_eq!(neon_deletes(&f), Vec::<String>::new());
}

#[test]
fn escape_at_review_changes_nothing() {
    let f = fixture();
    let t = &f.t;
    let ids = ids(&f, &t.repo, &[&f.dirty, &f.locked]);
    let mut ui = select(ScriptedUi::new(100, 30), &ids)
        .key(KeyCode::Enter)
        .text("remove")
        .key(KeyCode::Esc)
        .key(KeyCode::Char('q'));
    let (result, out, _) = run(&f, &t.repo, CLEANUP, &mut ui);
    assert_eq!(result.unwrap(), Status::Success);
    assert_eq!(out, "");
    assert!(
        ui.last_frame()
            .unwrap()
            .contains("Cancelled: nothing was changed")
    );
    assert!(t.has_worktree(&f.dirty) && t.has_worktree(&f.locked));
    assert!(t.has_branch("dirty") && t.has_branch("locked"));
    assert_eq!(neon_deletes(&f), Vec::<String>::new());
}

#[test]
fn ctrl_c_while_browsing_exits_130_without_running() {
    let f = fixture();
    let t = &f.t;
    let ids = ids(&f, &t.repo, &[&f.dirty]);
    let mut ui = select(ScriptedUi::new(100, 30), &ids)
        .key(KeyCode::Enter)
        .ctrl_c();
    let (result, out, _) = run(&f, &t.repo, CLEANUP, &mut ui);
    let status = result.unwrap();
    assert_eq!(status, Status::Interrupted(SIGINT));
    assert_eq!(status.code(), 130);
    assert_eq!(out, "");
    assert!(t.has_worktree(&f.dirty));
}

#[test]
fn signal_while_executing_stops_before_the_next_item() {
    let f = fixture();
    let t = &f.t;
    let ids = ids(&f, &t.repo, &[&f.dirty, &f.clean, &f.locked]);
    // One item at a time. Poll 1: before the run; poll 2: first drawing of
    // the status table; poll 3: after the first ItemStarted event.
    let mut ui = select(ScriptedUi::new(100, 30), &ids)
        .key(KeyCode::Enter)
        .text("remove locked")
        .key(KeyCode::Enter)
        .signal_on_poll(3, SIGTERM);
    let (result, out, _) = run(&f, &t.repo, &[CLEANUP, &["--jobs", "1"]].concat(), &mut ui);
    let status = result.unwrap();
    assert_eq!(status, Status::Interrupted(SIGTERM));
    assert_eq!(status.code(), 143);
    // Inventory order: dirty, feat/clean, locked. The first finished whole.
    assert!(!t.has_worktree(&f.dirty));
    assert!(!t.has_branch("dirty"));
    assert!(t.has_worktree(&f.clean) && t.has_worktree(&f.locked));
    assert_eq!(
        neon_deletes(&f),
        ["neon branches delete br-preview-dirty --project-id proj"]
    );
    assert!(
        out.contains("Interrupted: 1 removed, 0 failed · local branches deleted: 1 · Neon branches deleted: 1 · 2 not run (interrupted)"),
        "{out}"
    );
}

#[test]
fn a_failed_deletion_exits_1() {
    let f = fixture_with(|runner| {
        runner.fake.on(
            [
                "neon",
                "branches",
                "delete",
                "br-preview-dirty",
                "--project-id",
                "proj",
            ],
            Output::failure(1, "neon: boom"),
        );
    });
    let t = &f.t;
    let ids = ids(&f, &t.repo, &[&f.dirty]);
    let mut ui = select(ScriptedUi::new(100, 30), &ids)
        .key(KeyCode::Enter)
        .text("discard changes")
        .key(KeyCode::Enter)
        .key(KeyCode::Char('x'));
    let (result, out, _) = run(&f, &t.repo, CLEANUP, &mut ui);
    let status = result.unwrap();
    assert_eq!(status, Status::Failed);
    assert_eq!(status.code(), 1);
    assert!(!t.has_worktree(&f.dirty), "worktree and branch went first");
    assert!(out.contains("1 removed, 1 failed"), "{out}");
    assert!(out.contains("neon: boom"), "{out}");
}
