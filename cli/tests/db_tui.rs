//! `db cleanup` interactive flow end to end: a real temporary repository for
//! the git cross-links, `gh`/`neon` scripted, the TUI driven by `ScriptedUi`.

mod common;

use clap::Parser as _;
use common::{MixedRunner, TestRepo};
use progenes_cli::cmd::interactive::ScriptedUi;
use progenes_cli::config::Config;
use progenes_cli::sys::exec::Output;
use progenes_cli::tui::keymap::Keymap;
use progenes_cli::{Cli, Context, Status};
use ratatui::crossterm::event::KeyCode;

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;

const CLEANUP: &[&str] = &["progenes", "db", "cleanup"];
const DRY_RUN: &[&str] = &["progenes", "db", "cleanup", "--dry-run"];

const LIST: [&str; 7] = [
    "neon",
    "branches",
    "list",
    "--project-id",
    "proj",
    "--output",
    "json",
];

fn config() -> Config {
    Config::from_vars([("NEON_PROJECT_ID", "proj")])
}

/// Inventory order (archived first, then oldest): 0 `preview/old` (archived,
/// orphan), 1 `preview/open-pr` (open PR), 2 `preview/gone-merged` (orphan),
/// 3 `preview/feat/x` (worktree), 4 `preview/local-only` (local branch).
fn branches(skip: &[&str]) -> String {
    let all = serde_json::json!([
        {"id": "br-main", "name": "main", "default": true, "current_state": "ready"},
        {"id": "br-prot", "name": "staging", "protected": true, "current_state": "ready"},
        {"id": "br-wt", "name": "preview/feat/x", "current_state": "ready", "updated_at": "2026-03-01T00:00:00Z"},
        {"id": "br-merged", "name": "preview/gone-merged", "current_state": "ready", "updated_at": "2026-02-01T00:00:00Z"},
        {"id": "br-open", "name": "preview/open-pr", "current_state": "ready", "updated_at": "2026-01-01T00:00:00Z"},
        {"id": "br-arch", "name": "preview/old", "current_state": "archived", "updated_at": "2026-05-01T00:00:00Z"},
        {"id": "br-local", "name": "preview/local-only", "current_state": "ready", "updated_at": "2026-04-01T00:00:00Z"}
    ]);
    let kept: Vec<_> = all
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| !skip.contains(&b["id"].as_str().unwrap()))
        .cloned()
        .collect();
    serde_json::Value::Array(kept).to_string()
}

struct Fixture {
    t: TestRepo,
    runner: MixedRunner,
}

fn fixture() -> Fixture {
    fixture_with(|_| {})
}

/// [`fixture`], with `setup` registering runner rules first (first match wins).
fn fixture_with(setup: impl FnOnce(&MixedRunner)) -> Fixture {
    let t = TestRepo::new();
    t.add_worktree("feat/x", "x");
    t.git(["branch", "local-only"]);
    let runner = MixedRunner::new();
    setup(&runner);
    runner.github_available();
    runner.set_pr("gone-merged", 3, "MERGED", "x");
    runner.set_pr("open-pr", 4, "OPEN", "x");
    runner.neon_branches(&branches(&[]));
    runner
        .fake
        .on_prefix(["neon", "branches", "delete"], Output::ok(""));
    Fixture { t, runner }
}

fn run(
    f: &Fixture,
    argv: &[&str],
    config: Config,
    ui: &mut ScriptedUi,
) -> (anyhow::Result<Status>, String, String) {
    let cli = Cli::try_parse_from(argv).unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let result = {
        let mut ctx = Context {
            runner: &f.runner,
            cwd: f.t.repo.clone(),
            config,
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

fn deletes(f: &Fixture) -> Vec<String> {
    f.runner
        .fake
        .call_lines()
        .into_iter()
        .filter(|l| l.starts_with("neon branches delete"))
        .collect()
}

fn delete(id: &str) -> String {
    format!("neon branches delete {id} --project-id proj")
}

/// Goes to row `id` (`g` then `j`s) and selects it with Space.
fn select(ui: ScriptedUi, id: usize) -> ScriptedUi {
    ui.key(KeyCode::Char('g'))
        .repeat(KeyCode::Char('j'), id)
        .key(KeyCode::Char(' '))
}

#[test]
fn o_selects_orphans_and_y_deletes_exactly_them_by_id() {
    let f = fixture();
    let mut ui = ScriptedUi::new(100, 30)
        .key(KeyCode::Char('o'))
        .key(KeyCode::Enter)
        .key(KeyCode::Char('y'))
        .key(KeyCode::Char('q'));
    let (result, out, _) = run(&f, CLEANUP, config(), &mut ui);
    assert_eq!(result.unwrap(), Status::Success, "{out}");
    assert_eq!(ui.remaining(), 0);
    assert_eq!(ui.opened, 1);
    assert_eq!(deletes(&f), [delete("br-arch"), delete("br-merged")]);
    f.runner.fake.assert_no_unexpected();
    // Listed once for the scan, once right before deleting.
    let lists = f
        .runner
        .fake
        .call_lines()
        .iter()
        .filter(|l| l.starts_with("neon branches list"))
        .count();
    assert_eq!(lists, 2);
    assert!(
        ui.frames
            .iter()
            .any(|fr| fr.contains("Delete 2 Neon branches")),
        "review shown"
    );
    assert!(ui.last_frame().unwrap().contains("2 deleted, 0 failed"));
    assert!(out.contains("✓ neon branches delete br-arch"), "{out}");
    assert!(out.ends_with("2 deleted, 0 failed\n\n"), "{out}");
}

#[test]
fn a_branch_in_use_needs_the_phrase() {
    // `y` is only a letter of the phrase: no deletion.
    let f = fixture();
    let mut ui = select(ScriptedUi::new(100, 30), 3)
        .key(KeyCode::Enter)
        .key(KeyCode::Char('y'))
        .key(KeyCode::Enter)
        .key(KeyCode::Esc)
        .key(KeyCode::Char('q'));
    let (result, out, _) = run(&f, CLEANUP, config(), &mut ui);
    assert_eq!(result.unwrap(), Status::Success);
    assert_eq!(out, "");
    assert_eq!(deletes(&f), Vec::<String>::new());
    let review = ui
        .frames
        .iter()
        .find(|fr| fr.contains("Type \"delete in use\""))
        .expect("phrase asked");
    assert!(
        review.contains("⚠ local git branch feat/x still exists"),
        "{review}"
    );
    assert!(review.contains("⚠ worktree /"), "{review}");

    let f = fixture();
    let mut ui = select(ScriptedUi::new(100, 30), 3)
        .key(KeyCode::Enter)
        .text("delete in use")
        .key(KeyCode::Enter)
        .key(KeyCode::Char('q'));
    let (result, _, _) = run(&f, CLEANUP, config(), &mut ui);
    assert_eq!(result.unwrap(), Status::Success);
    assert_eq!(deletes(&f), [delete("br-wt")]);
}

#[test]
fn a_branch_deleted_remotely_is_refused_and_the_others_continue() {
    let f = fixture_with(|runner| {
        // The scan sees every branch; the re-check before deleting does not
        // see br-merged any more, and br-arch became protected.
        runner.fake.on_once(LIST, Output::ok(branches(&[])));
        let mut changed: serde_json::Value =
            serde_json::from_str(&branches(&["br-merged"])).unwrap();
        for b in changed.as_array_mut().unwrap() {
            if b["id"] == "br-local" {
                b["protected"] = serde_json::Value::Bool(true);
            }
        }
        runner.fake.on_once(LIST, Output::ok(changed.to_string()));
    });
    let mut ui = select(ScriptedUi::new(100, 30), 4)
        .key(KeyCode::Char('o'))
        .key(KeyCode::Enter)
        .text("delete in use")
        .key(KeyCode::Enter)
        .key(KeyCode::Char('q'));
    let (result, out, _) = run(&f, CLEANUP, config(), &mut ui);
    let status = result.unwrap();
    assert_eq!(status, Status::Failed);
    assert_eq!(status.code(), 1);
    assert_eq!(deletes(&f), [delete("br-arch")]);
    assert!(
        out.contains("✗ refused: br-merged no longer exists"),
        "{out}"
    );
    assert!(
        out.contains("✗ refused: br-local became the default or a protected branch"),
        "{out}"
    );
    assert!(out.contains("1 deleted, 2 failed"), "{out}");
}

#[test]
fn a_failed_deletion_exits_1_and_the_others_continue() {
    let f = fixture_with(|runner| {
        runner.fake.on(
            [
                "neon",
                "branches",
                "delete",
                "br-arch",
                "--project-id",
                "proj",
            ],
            Output::failure(1, "neon: boom"),
        );
    });
    let mut ui = ScriptedUi::new(100, 30)
        .key(KeyCode::Char('o'))
        .key(KeyCode::Enter)
        .key(KeyCode::Char('y'))
        .key(KeyCode::Char('x'));
    let (result, out, _) = run(&f, CLEANUP, config(), &mut ui);
    let status = result.unwrap();
    assert_eq!(status, Status::Failed);
    assert_eq!(status.code(), 1);
    assert_eq!(deletes(&f), [delete("br-arch"), delete("br-merged")]);
    assert!(out.contains("neon: boom"), "{out}");
    assert!(out.contains("1 deleted, 1 failed"), "{out}");
}

#[test]
fn dry_run_prints_the_plan_and_deletes_nothing() {
    let f = fixture();
    let mut ui = ScriptedUi::new(100, 30)
        .key(KeyCode::Char('A'))
        .key(KeyCode::Enter)
        .key(KeyCode::Char('y'));
    let (result, out, _) = run(&f, DRY_RUN, config(), &mut ui);
    assert_eq!(result.unwrap(), Status::Success);
    assert_eq!(ui.remaining(), 0);
    assert!(
        ui.frames[0].starts_with("db cleanup (dry run) · proj"),
        "{}",
        ui.frames[0]
    );
    assert!(out.starts_with("Dry run: nothing was changed."), "{out}");
    assert!(
        out.contains("• preview/old  [archived]  orphan\n    neon branches delete br-arch\n"),
        "{out}"
    );
    assert_eq!(deletes(&f), Vec::<String>::new());
    f.runner.fake.assert_no_unexpected();
}

#[test]
fn escape_and_ctrl_c_change_nothing() {
    let f = fixture();
    let mut ui = ScriptedUi::new(100, 30)
        .key(KeyCode::Char('o'))
        .key(KeyCode::Enter)
        .key(KeyCode::Esc)
        .key(KeyCode::Esc);
    let (result, out, _) = run(&f, CLEANUP, config(), &mut ui);
    assert_eq!(result.unwrap(), Status::Success);
    assert_eq!(out, "");
    assert_eq!(deletes(&f), Vec::<String>::new());

    let f = fixture();
    let mut ui = ScriptedUi::new(100, 30)
        .key(KeyCode::Char('o'))
        .key(KeyCode::Enter)
        .ctrl_c();
    let (result, out, _) = run(&f, CLEANUP, config(), &mut ui);
    let status = result.unwrap();
    assert_eq!(status, Status::Interrupted(SIGINT));
    assert_eq!(status.code(), 130);
    assert_eq!(out, "");
    assert_eq!(deletes(&f), Vec::<String>::new());
}

#[test]
fn signal_while_deleting_stops_before_the_next_branch() {
    let f = fixture();
    // Poll 1: before the first branch; poll 2: after its Started event.
    let mut ui = ScriptedUi::new(100, 30)
        .key(KeyCode::Char('o'))
        .key(KeyCode::Enter)
        .key(KeyCode::Char('y'))
        .signal_on_poll(2, SIGTERM);
    let (result, out, _) = run(&f, CLEANUP, config(), &mut ui);
    let status = result.unwrap();
    assert_eq!(status, Status::Interrupted(SIGTERM));
    assert_eq!(status.code(), 143);
    assert_eq!(deletes(&f), [delete("br-arch")]);
    assert!(
        out.contains("Interrupted: 1 deleted, 0 failed · 1 not run (interrupted)"),
        "{out}"
    );
}

#[test]
fn bepo_keymap_navigates_with_s_and_r() {
    let f = fixture();
    let mut ui = ScriptedUi::new(100, 30)
        .with_keymap(Keymap::Bepo)
        .key(KeyCode::Char('g'))
        .repeat(KeyCode::Char('s'), 3)
        .key(KeyCode::Char('r'))
        .key(KeyCode::Char(' '))
        .key(KeyCode::Char('?'))
        .key(KeyCode::Char('x'))
        .key(KeyCode::Enter)
        .key(KeyCode::Char('y'))
        .key(KeyCode::Char('r'))
        .key(KeyCode::Char('q'));
    let (result, _, _) = run(&f, CLEANUP, config(), &mut ui);
    assert_eq!(result.unwrap(), Status::Success);
    assert_eq!(ui.remaining(), 0);
    assert_eq!(deletes(&f), [delete("br-merged")]);
    let help = ui
        .frames
        .iter()
        .find(|fr| fr.contains("Layout: bépo"))
        .expect("help popup");
    assert!(
        help.contains("orphans") && help.contains("archived"),
        "{help}"
    );
    assert!(
        !help.contains("options of the row"),
        "o is not an options key here"
    );
}

#[test]
fn empty_inventory_and_missing_project_never_open_the_tui() {
    let f = fixture_with(|runner| {
        runner.fake.on(
            LIST,
            Output::ok(r#"[{"id": "br-main", "name": "main", "default": true}]"#),
        );
    });
    let mut ui = ScriptedUi::new(100, 30);
    let (result, out, _) = run(&f, CLEANUP, config(), &mut ui);
    assert_eq!(result.unwrap(), Status::Success);
    assert_eq!(out, "No deletable branches found.\n");
    assert_eq!(ui.opened, 0);

    let f = fixture();
    let mut ui = ScriptedUi::new(100, 30);
    let (result, _, _) = run(&f, CLEANUP, Config::default(), &mut ui);
    assert_eq!(
        result.unwrap_err().to_string(),
        "NEON_PROJECT_ID not set in mise.toml"
    );
    assert_eq!(ui.opened, 0);
    assert_eq!(f.runner.fake.calls().len(), 0);
}
