//! Agent mode (no terminal, `NoUi`): `worktree cleanup --select …` on real
//! temporary repositories and `db cleanup --select/--orphans/--archived`
//! with `gh`/`neon` scripted on a `FakeRunner`; plus the real binary for the
//! one-JSON-document rule.

mod common;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Parser as _;
use common::{MixedRunner, TestRepo};
use progenes_cli::cmd::interactive::NoUi;
use progenes_cli::config::Config;
use progenes_cli::sys::exec::Output;
use progenes_cli::{Cli, Context, Status};
use serde_json::{Value, json};

fn config() -> Config {
    Config::from_vars([("NEON_PROJECT_ID", "proj")])
}

struct Run {
    status: Status,
    out: String,
    err: String,
}

impl Run {
    /// stdout must be exactly one JSON document.
    fn json(&self) -> Value {
        serde_json::from_str(&self.out).unwrap_or_else(|e| {
            panic!(
                "stdout is not one JSON document ({e}):\n{}\nstderr:\n{}",
                self.out, self.err
            )
        })
    }

    /// A JSON error document of `kind` with exit code `code`.
    fn error(&self, code: u8, kind: &str) -> Value {
        let doc = self.json();
        assert_eq!(self.status.code(), code, "{doc}\n{}", self.err);
        assert_eq!(doc["error"]["kind"], kind, "{doc}");
        assert!(doc["error"]["message"].is_string(), "{doc}");
        assert!(self.err.contains("error: "), "{}", self.err);
        doc["error"].clone()
    }
}

/// Runs `progenes <args>` in `cwd` without a terminal. An error returned to
/// `main` panics: under `--json` and for usage errors nothing escapes.
fn run(runner: &MixedRunner, cwd: &Path, config: Config, args: &[&str]) -> Run {
    let cli = Cli::try_parse_from(std::iter::once("progenes").chain(args.iter().copied()))
        .unwrap_or_else(|e| panic!("{args:?}: {e}"));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let result = {
        let mut ctx = Context {
            runner,
            cwd: cwd.to_path_buf(),
            config,
            out: &mut out,
            err: &mut err,
            ui: &mut NoUi,
        };
        progenes_cli::run_with(&cli, &mut ctx)
    };
    let (out, err) = (
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    );
    let status = result.unwrap_or_else(|e| panic!("{args:?}: {e:#}\nstderr: {err}"));
    Run { status, out, err }
}

// ---- worktree cleanup --------------------------------------------------------

fn neon_json(names: &[&str]) -> String {
    let branches: Vec<_> = std::iter::once(json!({
        "id": "br-main", "name": "main", "default": true, "current_state": "ready"
    }))
    .chain(names.iter().map(|n| {
        json!({"id": format!("br-{}", n.replace('/', "-")), "name": n, "current_state": "ready"})
    }))
    .collect();
    Value::Array(branches).to_string()
}

struct Fixture {
    t: TestRepo,
    /// `feat/safe`: merged PR whose head is HEAD → safe.
    safe: PathBuf,
    /// `feat/clean`: no PR → unmerged.
    clean: PathBuf,
    /// `dirty`: untracked file → unmerged, dirty.
    dirty: PathBuf,
    /// `locked` → unmerged, locked.
    locked: PathBuf,
    /// `gone`: directory deleted, merged PR → prunable.
    gone: PathBuf,
    runner: MixedRunner,
}

fn fixture() -> Fixture {
    fixture_with(|_| {})
}

/// [`fixture`], with `setup` registering runner rules first (first match wins).
fn fixture_with(setup: impl FnOnce(&MixedRunner)) -> Fixture {
    let t = TestRepo::new();
    let safe = t.add_worktree("feat/safe", "safe");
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
    runner.github_available();
    runner.set_pr("feat/safe", 1, "MERGED", &t.rev(&t.repo, "feat/safe"));
    runner.set_pr("gone", 2, "MERGED", &t.rev(&t.repo, "gone"));
    runner.neon_branches(&neon_json(&[
        "preview/feat/safe",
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
        safe,
        clean,
        dirty,
        locked,
        gone,
        runner,
    }
}

impl Fixture {
    fn run(&self, args: &[&str]) -> Run {
        run(&self.runner, &self.t.repo, config(), args)
    }

    fn neon_deletes(&self) -> Vec<String> {
        let mut deletes: Vec<String> = self
            .runner
            .fake
            .call_lines()
            .into_iter()
            .filter(|l| l.starts_with("neon branches delete"))
            .collect();
        deletes.sort();
        deletes
    }

    /// Every worktree and branch of the fixture is still there.
    fn assert_untouched(&self) {
        for path in [
            &self.safe,
            &self.clean,
            &self.dirty,
            &self.locked,
            &self.gone,
        ] {
            assert!(self.t.has_worktree(path), "{}", path.display());
        }
        for branch in ["feat/safe", "feat/clean", "dirty", "locked", "gone"] {
            assert!(self.t.has_branch(branch), "{branch}");
        }
        assert_eq!(self.neon_deletes(), Vec::<String>::new());
    }
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

const CLEANUP: [&str; 2] = ["worktree", "cleanup"];

fn cleanup<'a>(args: &[&'a str]) -> Vec<&'a str> {
    CLEANUP
        .iter()
        .copied()
        .chain(args.iter().copied())
        .collect()
}

#[test]
fn dry_run_json_selects_by_path_and_branch_and_changes_nothing() {
    let f = fixture();
    // Absolute path, path relative to the cwd (the main checkout), branch.
    let run = f.run(&cleanup(&[
        "--select",
        s(&f.dirty),
        "../locked",
        "feat/clean",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(run.status, Status::Success, "{}", run.err);
    let doc = run.json();
    assert_eq!(doc["dry_run"], true);
    assert_eq!(
        doc["confirmation"],
        json!({"kind": "phrase", "phrase": "remove locked"})
    );
    assert_eq!(doc["risks"], json!(["unmerged", "dirty", "locked"]));
    let items = doc["items"].as_array().unwrap();
    let paths: Vec<&str> = items.iter().map(|i| i["path"].as_str().unwrap()).collect();
    // Inventory order (by branch name), whatever the order of --select.
    assert_eq!(paths, [s(&f.dirty), s(&f.clean), s(&f.locked)]);
    let dirty = &items[0];
    assert_eq!(dirty["branch"], "dirty");
    assert_eq!(dirty["risks"], json!(["unmerged", "dirty"]));
    assert_eq!(
        dirty["options"],
        json!({"delete_branch": true, "delete_neon": true})
    );
    assert_eq!(
        dirty["actions"],
        json!([
            {"kind": "remove_worktree", "path": s(&f.dirty), "force": 1},
            // No commit of its own: merged into main, `-d`.
            {"kind": "delete_branch", "name": "dirty", "force": false},
            {"kind": "delete_neon_branch", "id": "br-preview-dirty", "name": "preview/dirty"},
        ])
    );
    assert_eq!(items[2]["actions"][0]["force"], 2);
    assert_eq!(dirty["kept"], json!([]));
    assert!(doc["warnings"].is_array());
    f.assert_untouched();
    f.runner.fake.assert_no_unexpected();
}

#[test]
fn text_dry_run_prints_the_plan_and_the_confirmation_to_give() {
    let f = fixture();
    let run = f.run(&cleanup(&["--select", "feat/safe", "gone", "--dry-run"]));
    assert_eq!(run.status, Status::Success);
    assert!(
        run.out.starts_with("Dry run: nothing was changed."),
        "{}",
        run.out
    );
    assert!(run.out.contains("git worktree remove"), "{}", run.out);
    assert!(
        run.out.trim_end().ends_with("Confirm with: --yes"),
        "{}",
        run.out
    );
    f.assert_untouched();
}

#[test]
fn selection_errors_change_nothing_and_exit_2() {
    let f = fixture();
    let cases: [(&[&str], &str); 4] = [
        (&["nope"], "nope: no worktree"),
        (&["main"], "main checkout cannot be removed"),
        (&[s(&f.t.repo)], "main checkout cannot be removed"),
        // One bad argument spoils the whole selection.
        (&["feat/safe", "../nowhere"], "../nowhere: no worktree"),
    ];
    for (select, expected) in cases {
        for json in [true, false] {
            let mut args = cleanup(&["--select"]);
            args.extend_from_slice(select);
            args.push("--yes");
            if json {
                args.push("--json");
            }
            let run = f.run(&args);
            if json {
                let error = run.error(2, "invalid_selection");
                let message = error["message"].as_str().unwrap();
                assert!(message.contains(expected), "{message}");
                assert!(error["selection"].is_array(), "{error}");
            } else {
                assert_eq!(run.status, Status::Usage);
                assert_eq!(run.out, "");
                assert!(run.err.contains(expected), "{}", run.err);
            }
        }
    }
    f.assert_untouched();
}

#[test]
fn a_name_that_is_both_a_path_and_a_branch_is_ambiguous() {
    let t = TestRepo::new();
    // `feature` is the directory of one worktree (relative to the main
    // checkout) and the branch of another.
    let inside = t.repo.join("feature");
    t.git([
        OsStr::new("worktree"),
        OsStr::new("add"),
        OsStr::new("--quiet"),
        OsStr::new("-b"),
        OsStr::new("x"),
        inside.as_os_str(),
    ]);
    let other = t.add_worktree("feature", "y");
    let runner = MixedRunner::new();
    runner.github_down();
    let run = run(
        &runner,
        &t.repo,
        Config::default(),
        &[
            "worktree", "cleanup", "--select", "feature", "--yes", "--json",
        ],
    );
    let error = run.error(2, "invalid_selection");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("ambiguous"), "{message}");
    assert!(
        message.contains(s(&inside)) && message.contains(s(&other)),
        "{message}"
    );
    assert!(t.has_worktree(&inside) && t.has_worktree(&other));
}

#[test]
fn phrases_are_required_per_risk_and_yes_is_not_enough() {
    let f = fixture();
    let cases = [
        ("feat/clean", &f.clean, "remove unmerged", "unmerged"),
        ("dirty", &f.dirty, "discard changes", "unmerged,dirty"),
        ("locked", &f.locked, "remove locked", "unmerged,locked"),
    ];
    for (branch, path, phrase, risks) in cases {
        let refusals: [&[&str]; 4] = [
            &[],
            &["--yes"],
            &["--confirm", "remove"],
            &["--confirm", "yes"],
        ];
        for extra in refusals {
            let mut args = cleanup(&["--select", branch, "--json"]);
            args.extend_from_slice(extra);
            let run = f.run(&args);
            let error = run.error(2, "confirmation_required");
            assert_eq!(
                error["confirmation"],
                json!({"kind": "phrase", "phrase": phrase}),
                "{extra:?}"
            );
            let message = error["message"].as_str().unwrap();
            assert!(
                message.contains(&format!("--confirm \"{phrase}\"")),
                "{message}"
            );
            assert!(message.contains("nothing was changed"), "{message}");
            let item = &error["risks"][0];
            assert_eq!(item["path"], s(path));
            assert_eq!(item["branch"], branch);
            let labels: Vec<&str> = item["risks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r.as_str().unwrap())
                .collect();
            assert_eq!(labels.join(","), risks);
            // Without --json: same refusal, on stderr.
            let mut args = cleanup(&["--select", branch]);
            args.extend_from_slice(extra);
            let run = f.run(&args);
            assert_eq!(run.status, Status::Usage);
            assert_eq!(run.out, "");
            assert!(run.err.contains(phrase), "{}", run.err);
        }
        f.assert_untouched();
    }
    for (branch, path, phrase, _) in cases {
        let run = f.run(&cleanup(&["--select", branch, "--confirm", phrase]));
        assert_eq!(run.status, Status::Success, "{}", run.err);
        assert!(!f.t.has_worktree(path), "{branch} removed");
        assert!(!f.t.has_branch(branch), "{branch} deleted");
        assert!(run.out.contains("1 removed, 0 failed"), "{}", run.out);
        assert!(
            run.err.contains("✓ git worktree remove"),
            "progress: {}",
            run.err
        );
    }
    // The most severe phrase of a combined plan wins.
    let f = fixture();
    let run = f.run(&cleanup(&[
        "--select",
        "dirty",
        "locked",
        "--confirm",
        "discard changes",
        "--json",
    ]));
    let error = run.error(2, "confirmation_required");
    assert_eq!(error["confirmation"]["phrase"], "remove locked");
    assert_eq!(error["risks"].as_array().unwrap().len(), 2);
    f.assert_untouched();
}

#[test]
fn yes_runs_a_safe_and_prunable_plan_with_a_json_report() {
    let f = fixture();
    let run = f.run(&cleanup(&["--select", "feat/safe", s(&f.gone), "--json"]));
    let error = run.error(2, "confirmation_required");
    assert_eq!(error["confirmation"], json!({"kind": "yes"}));
    f.assert_untouched();

    let run = f.run(&cleanup(&[
        "--select",
        "feat/safe",
        s(&f.gone),
        "--yes",
        "--json",
    ]));
    assert_eq!(run.status, Status::Success, "{}", run.err);
    let doc = run.json();
    assert_eq!(
        doc["summary"],
        json!({"removed": 2, "failed": 0, "not_run": 0, "branches_deleted": 2,
               "neon_deleted": 2, "interrupted": null})
    );
    let items = doc["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let safe = &items[0];
    assert_eq!(safe["path"], s(&f.safe));
    assert_eq!(safe["status"], "done");
    assert!(safe.get("reason").is_none());
    assert_eq!(
        safe["actions"],
        json!([
            {"kind": "remove_worktree", "path": s(&f.safe), "force": 0, "outcome": "done"},
            {"kind": "delete_branch", "name": "feat/safe", "force": false, "outcome": "done"},
            {"kind": "delete_neon_branch", "id": "br-preview-feat-safe",
             "name": "preview/feat/safe", "outcome": "done"},
        ])
    );
    assert_eq!(items[1]["status"], "done");
    assert!(!f.t.has_worktree(&f.safe) && !f.t.has_worktree(&f.gone));
    assert!(!f.t.has_branch("feat/safe") && !f.t.has_branch("gone"));
    assert_eq!(
        f.neon_deletes(),
        [
            "neon branches delete br-preview-feat-safe --project-id proj",
            "neon branches delete br-preview-gone --project-id proj",
        ]
    );
    // Progress lines on stderr, never on stdout.
    assert!(run.err.contains("▸ "), "{}", run.err);
    f.runner.fake.assert_no_unexpected();
}

#[test]
fn keep_branch_and_keep_neon_apply_to_the_whole_selection() {
    let f = fixture();
    let args = cleanup(&[
        "--select",
        "feat/clean",
        "dirty",
        "--keep-branch",
        "--keep-neon",
        "--dry-run",
        "--json",
    ]);
    let doc = f.run(&args).json();
    for item in doc["items"].as_array().unwrap() {
        assert_eq!(
            item["options"],
            json!({"delete_branch": false, "delete_neon": false})
        );
        assert_eq!(item["actions"].as_array().unwrap().len(), 1, "{item}");
    }

    let run = f.run(&cleanup(&[
        "--select",
        "feat/clean",
        "--keep-branch",
        "--keep-neon",
        "--confirm",
        "remove unmerged",
    ]));
    assert_eq!(run.status, Status::Success, "{}", run.err);
    assert!(!f.t.has_worktree(&f.clean));
    assert!(f.t.has_branch("feat/clean"), "branch kept");
    assert_eq!(f.neon_deletes(), Vec::<String>::new(), "Neon kept");

    // Each flag alone keeps only its own branch (like the TUI options).
    let run = f.run(&cleanup(&[
        "--select",
        "dirty",
        "--keep-neon",
        "--confirm",
        "discard changes",
    ]));
    assert_eq!(run.status, Status::Success, "{}", run.err);
    assert!(!f.t.has_branch("dirty"), "branch deleted");
    assert_eq!(f.neon_deletes(), Vec::<String>::new(), "Neon kept");

    let run = f.run(&cleanup(&[
        "--select",
        "locked",
        "--keep-branch",
        "--confirm",
        "remove locked",
    ]));
    assert_eq!(run.status, Status::Success, "{}", run.err);
    assert!(f.t.has_branch("locked"), "branch kept");
    assert_eq!(
        f.neon_deletes(),
        ["neon branches delete br-preview-locked --project-id proj"]
    );
}

#[test]
fn a_failed_action_gives_exit_code_1_and_a_failed_item() {
    let f = fixture_with(|runner| {
        runner.fake.on_prefix(
            ["neon", "branches", "delete"],
            Output::failure(1, "neon: permission denied"),
        );
    });
    let run = f.run(&cleanup(&["--select", "feat/safe", "--yes", "--json"]));
    assert_eq!(run.status, Status::Failed);
    let doc = run.json();
    assert_eq!(doc["summary"]["removed"], 1);
    assert_eq!(doc["summary"]["failed"], 1);
    let item = &doc["items"][0];
    assert_eq!(item["status"], "failed");
    assert!(
        item["reason"]
            .as_str()
            .unwrap()
            .contains("permission denied"),
        "{item}"
    );
    assert_eq!(item["actions"][2]["outcome"], "failed");
}

#[test]
fn dry_run_json_without_a_selection_is_a_usage_error() {
    let f = fixture();
    let run = f.run(&cleanup(&["--dry-run", "--json"]));
    let error = run.error(2, "usage");
    assert!(error["message"].as_str().unwrap().contains("--select"));
    // --json alone is still the inventory, unchanged.
    let run = f.run(&cleanup(&["--json"]));
    assert_eq!(run.status, Status::Success);
    assert!(run.json()["rows"].is_array());
    f.assert_untouched();
}

#[test]
fn inventory_errors_are_json_under_json() {
    let f = fixture();
    // No repository: the inventory error is a JSON document too.
    let run = run(
        &f.runner,
        &f.t.root,
        config(),
        &cleanup(&["--select", "x", "--yes", "--json"]),
    );
    run.error(1, "git");
}

// ---- db cleanup ----------------------------------------------------------------

const LIST: [&str; 7] = [
    "neon",
    "branches",
    "list",
    "--project-id",
    "proj",
    "--output",
    "json",
];

/// Inventory order: `preview/old` (archived, orphan), `preview/open-pr`
/// (open PR), `preview/gone-merged` (orphan), `preview/feat/x` (worktree),
/// `preview/local-only` (local branch); `main` and `staging` (protected)
/// are not deletable.
fn db_fixture() -> (TestRepo, MixedRunner) {
    db_fixture_with(|_| {})
}

/// [`db_fixture`], with `setup` registering runner rules first (first match wins).
fn db_fixture_with(setup: impl FnOnce(&MixedRunner)) -> (TestRepo, MixedRunner) {
    let t = TestRepo::new();
    t.add_worktree("feat/x", "x");
    t.git(["branch", "local-only"]);
    let runner = MixedRunner::new();
    setup(&runner);
    runner.github_available();
    runner.set_pr("gone-merged", 3, "MERGED", "x");
    runner.set_pr("open-pr", 4, "OPEN", "x");
    runner.neon_branches(
        &json!([
            {"id": "br-main", "name": "main", "default": true, "current_state": "ready"},
            {"id": "br-prot", "name": "staging", "protected": true, "current_state": "ready"},
            {"id": "br-wt", "name": "preview/feat/x", "current_state": "ready", "updated_at": "2026-03-01T00:00:00Z"},
            {"id": "br-merged", "name": "preview/gone-merged", "current_state": "ready", "updated_at": "2026-02-01T00:00:00Z"},
            {"id": "br-open", "name": "preview/open-pr", "current_state": "ready", "updated_at": "2026-01-01T00:00:00Z"},
            {"id": "br-arch", "name": "preview/old", "current_state": "archived", "updated_at": "2026-05-01T00:00:00Z"},
            {"id": "br-local", "name": "preview/local-only", "current_state": "ready", "updated_at": "2026-04-01T00:00:00Z"}
        ])
        .to_string(),
    );
    runner
        .fake
        .on_prefix(["neon", "branches", "delete"], Output::ok(""));
    (t, runner)
}

fn db_deletes(runner: &MixedRunner) -> Vec<String> {
    runner
        .fake
        .call_lines()
        .into_iter()
        .filter(|l| l.starts_with("neon branches delete"))
        .collect()
}

fn list_calls(runner: &MixedRunner) -> usize {
    let list = LIST.join(" ");
    runner
        .fake
        .call_lines()
        .iter()
        .filter(|l| **l == list)
        .count()
}

fn db<'a>(args: &[&'a str]) -> Vec<&'a str> {
    ["db", "cleanup"]
        .into_iter()
        .chain(args.iter().copied())
        .collect()
}

#[test]
fn db_orphans_yes_deletes_exactly_the_orphans_by_id() {
    let (t, runner) = db_fixture();
    let run = run(
        &runner,
        &t.repo,
        config(),
        &db(&["--orphans", "--yes", "--json"]),
    );
    assert_eq!(run.status, Status::Success, "{}", run.err);
    let doc = run.json();
    assert_eq!(
        doc["summary"],
        json!({"deleted": 2, "failed": 0, "not_run": 0, "interrupted": null})
    );
    assert_eq!(
        doc["items"],
        json!([
            {"id": "br-arch", "name": "preview/old", "status": "done",
             "actions": [{"kind": "delete_neon_branch", "id": "br-arch", "name": "preview/old", "outcome": "done"}]},
            {"id": "br-merged", "name": "preview/gone-merged", "status": "done",
             "actions": [{"kind": "delete_neon_branch", "id": "br-merged", "name": "preview/gone-merged", "outcome": "done"}]},
        ])
    );
    assert_eq!(
        db_deletes(&runner),
        [
            "neon branches delete br-arch --project-id proj",
            "neon branches delete br-merged --project-id proj",
        ]
    );
    // Inventory, then the re-read right before the first deletion.
    assert_eq!(list_calls(&runner), 2);
    runner.fake.assert_no_unexpected();
}

#[test]
fn db_in_use_branch_needs_the_phrase() {
    let (t, runner) = db_fixture();
    for extra in [&[][..], &["--yes"], &["--confirm", "delete"]] {
        let mut args = db(&["--select", "br-open", "--json"]);
        args.extend_from_slice(extra);
        let run = run(&runner, &t.repo, config(), &args);
        let error = run.error(2, "confirmation_required");
        assert_eq!(
            error["confirmation"],
            json!({"kind": "phrase", "phrase": "delete in use"})
        );
        assert_eq!(
            error["risks"],
            json!([{"id": "br-open", "name": "preview/open-pr", "in_use": true,
                    "risks": ["PR #4 is open"]}])
        );
    }
    assert_eq!(db_deletes(&runner), Vec::<String>::new());

    let run = run(
        &runner,
        &t.repo,
        config(),
        &db(&["--select", "br-open", "--confirm", "delete in use"]),
    );
    assert_eq!(run.status, Status::Success, "{}", run.err);
    assert_eq!(run.out, "1 deleted, 0 failed\n");
    assert_eq!(
        db_deletes(&runner),
        ["neon branches delete br-open --project-id proj"]
    );
}

#[test]
fn db_dry_run_json_lists_the_plan_and_its_confirmation() {
    let (t, runner) = db_fixture();
    let run = run(
        &runner,
        &t.repo,
        config(),
        &db(&["--archived", "--select", "br-wt", "--dry-run", "--json"]),
    );
    assert_eq!(run.status, Status::Success, "{}", run.err);
    let doc = run.json();
    assert_eq!(doc["dry_run"], true);
    assert_eq!(
        doc["confirmation"],
        json!({"kind": "phrase", "phrase": "delete in use"})
    );
    let ids: Vec<&str> = doc["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["br-arch", "br-wt"]);
    let wt = &doc["items"][1];
    assert_eq!(wt["in_use"], true);
    assert_eq!(wt["git_branch"], "feat/x");
    assert_eq!(
        wt["actions"],
        json!([{"kind": "delete_neon_branch", "id": "br-wt", "name": "preview/feat/x"}])
    );
    assert_eq!(doc["items"][0]["archived"], true);
    assert_eq!(db_deletes(&runner), Vec::<String>::new());
    assert_eq!(list_calls(&runner), 1, "a dry run does not re-read");
}

#[test]
fn db_selection_takes_deletable_ids_only() {
    let (t, runner) = db_fixture();
    for id in ["preview/old", "br-main", "br-prot", "br-nope"] {
        let run = run(
            &runner,
            &t.repo,
            config(),
            &db(&["--select", id, "--yes", "--json"]),
        );
        let error = run.error(2, "invalid_selection");
        assert_eq!(error["unknown_ids"], json!([id]));
    }
    assert_eq!(db_deletes(&runner), Vec::<String>::new());
    // Nothing selected (no archived branch left): nothing to confirm or run.
    let (t, runner) = db_fixture_with(|runner| runner.neon_branches("[]"));
    let run = run(&runner, &t.repo, config(), &db(&["--archived", "--json"]));
    assert_eq!(run.status, Status::Success, "{}", run.err);
    assert_eq!(run.json()["items"], json!([]));
}

#[test]
fn db_refusal_by_the_re_read_is_exit_code_1() {
    // The inventory sees br-arch; the re-read no longer does.
    let (t, runner) = db_fixture_with(|runner| {
        runner.fake.on_once(
            LIST,
            Output::ok(
                json!([{"id": "br-arch", "name": "preview/old", "current_state": "archived"}])
                    .to_string(),
            ),
        );
        runner.fake.on_once(LIST, Output::ok("[]"));
    });
    let run = run(
        &runner,
        &t.repo,
        config(),
        &db(&["--select", "br-arch", "--yes", "--json"]),
    );
    assert_eq!(run.status, Status::Failed, "{}", run.err);
    let item = &run.json()["items"][0];
    assert_eq!(item["status"], "refused");
    assert!(
        item["reason"]
            .as_str()
            .unwrap()
            .contains("no longer exists")
    );
    assert_eq!(db_deletes(&runner), Vec::<String>::new());
}

#[test]
fn db_without_project_is_a_config_error() {
    let (t, runner) = db_fixture();
    let run = run(
        &runner,
        &t.repo,
        Config::default(),
        &db(&["--orphans", "--yes", "--json"]),
    );
    run.error(1, "config");
}

// ---- real binary -----------------------------------------------------------------

/// The real binary in `cwd` with a minimal environment (no Neon project, git
/// isolated).
fn binary(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_progenes"))
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap()
}

#[test]
fn binary_errors_under_json_are_one_document_on_stdout() {
    let t = TestRepo::new();
    let cases: [(&Path, &[&str], i32, &str); 4] = [
        // Usage error found by the command (before any inventory).
        (
            &t.repo,
            &["worktree", "cleanup", "--dry-run", "--json"],
            2,
            "usage",
        ),
        // Usage error found by clap.
        (
            &t.repo,
            &["worktree", "cleanup", "--list", "--json"],
            2,
            "usage",
        ),
        // Missing configuration.
        (
            &t.repo,
            &["db", "cleanup", "--orphans", "--yes", "--json"],
            1,
            "config",
        ),
        // Not a repository (git fails before gh or neon would run).
        (
            &t.root,
            &["worktree", "cleanup", "--select", "x", "--yes", "--json"],
            1,
            "git",
        ),
    ];
    for (cwd, args, code, kind) in cases {
        let out = binary(cwd, args);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        let doc: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: not one JSON document ({e}): {out:?}"));
        assert_eq!(doc["error"]["kind"], kind, "{args:?}: {doc}");
        assert!(doc["error"]["message"].is_string());
        assert!(!out.stderr.is_empty(), "the message is on stderr too");
    }
    // Without --json, the error is text on stderr only.
    let out = binary(&t.repo, &["worktree", "cleanup", "--dry-run"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    assert!(String::from_utf8_lossy(&out.stderr).contains("--select"));
}
