//! Inventory, plan and executor against real temporary repositories, with
//! `gh` and `neon` scripted; `--list`/`--json` end to end through `run_with`.

mod common;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use clap::Parser as _;
use common::{MixedRunner, TestRepo};
use progenes_cli::cmd::interactive::NoUi;
use progenes_cli::config::Config;
use progenes_cli::execute::{ActionOutcome, Event, Report, execute};
use progenes_cli::model::risk::{Confirmation, Risk, RiskSet};
use progenes_cli::model::worktree::{NeonLink, WorktreeInventory, scan_worktrees};
use progenes_cli::plan::{Action, Plan, Selection, build_plan};
use progenes_cli::sys::exec::Output;
use progenes_cli::sys::gh::PrLookup;
use progenes_cli::sys::git::{FileStatus, Git};
use progenes_cli::sys::neon::Neon;
use progenes_cli::{Cli, Context, Status};

fn config() -> Config {
    Config::from_vars([("NEON_PROJECT_ID", "proj")])
}

fn neon_json(names: &[&str]) -> String {
    let branches: Vec<_> = std::iter::once(serde_json::json!({
        "id": "br-main", "name": "main", "default": true, "current_state": "ready",
        "updated_at": "2026-01-01T00:00:00Z"
    }))
    .chain(names.iter().map(|n| {
        serde_json::json!({
            "id": format!("br-{}", n.replace('/', "-")), "name": n, "current_state": "ready",
            "updated_at": "2026-06-01T00:00:00Z"
        })
    }))
    .collect();
    serde_json::Value::Array(branches).to_string()
}

fn lock(t: &TestRepo, path: &Path) {
    t.git([
        OsStr::new("worktree"),
        OsStr::new("lock"),
        OsStr::new("--reason"),
        OsStr::new("on usb"),
        path.as_os_str(),
    ]);
}

fn add_detached(t: &TestRepo, name: &str) -> PathBuf {
    let path = t.root.join(name);
    t.git([
        OsStr::new("worktree"),
        OsStr::new("add"),
        OsStr::new("--quiet"),
        OsStr::new("--detach"),
        path.as_os_str(),
    ]);
    path
}

fn set(risks: &[Risk]) -> RiskSet {
    risks.iter().copied().collect()
}

fn row_by_path<'a>(
    inv: &'a WorktreeInventory,
    path: &Path,
) -> &'a progenes_cli::model::worktree::WorktreeRow {
    inv.rows
        .iter()
        .find(|r| r.path == path)
        .unwrap_or_else(|| panic!("no row for {}: {inv:#?}", path.display()))
}

struct Fixture {
    t: TestRepo,
    clean: PathBuf,
    dirty: PathBuf,
    locked: PathBuf,
    gone: PathBuf,
    detached: PathBuf,
    master: PathBuf,
}

/// primary (main) + clean, dirty, locked, prunable, detached and `master` worktrees.
fn fixture() -> Fixture {
    let t = TestRepo::new();
    let clean = t.add_worktree("feat/clean", "clean");
    let dirty = t.add_worktree("dirty", "dirty");
    std::fs::write(dirty.join("untracked"), "x").unwrap();
    let locked = t.add_worktree("locked", "locked");
    lock(&t, &locked);
    let gone = t.add_worktree("gone", "gone");
    std::fs::remove_dir_all(&gone).unwrap();
    let detached = add_detached(&t, "detached");
    let master = t.add_worktree("master", "master");
    Fixture {
        t,
        clean,
        dirty,
        locked,
        gone,
        detached,
        master,
    }
}

#[test]
fn inventory_classifies_every_kind_of_worktree() {
    let f = fixture();
    let runner = MixedRunner::new();
    runner.github_available();
    let head = f.t.rev(&f.clean, "HEAD");
    runner.set_pr("feat/clean", 7, "MERGED", &head);
    runner.set_pr(
        "dirty",
        8,
        "MERGED",
        "0000000000000000000000000000000000000000",
    );
    runner.neon_branches(&neon_json(&["preview/feat/clean"]));

    let inv = scan_worktrees(&runner, &f.dirty, &config()).unwrap();
    runner.fake.assert_no_unexpected();
    assert!(inv.warnings.is_empty(), "{:?}", inv.warnings);
    assert_eq!(inv.default_branch.as_deref(), Some("main"));
    assert_eq!(inv.primary, f.t.repo);

    // Order: primary, current, by branch, detached last; ids are positions.
    let order: Vec<&Path> = inv.rows.iter().map(|r| r.path.as_path()).collect();
    assert_eq!(
        order,
        [
            f.t.repo.as_path(),
            &f.dirty,
            &f.clean,
            &f.gone,
            &f.locked,
            &f.master,
            &f.detached
        ]
    );
    assert!(inv.rows.iter().enumerate().all(|(i, r)| r.id == i));

    let primary = &inv.rows[0];
    assert!(primary.is_primary && primary.risks.contains(Risk::Primary));

    let clean = row_by_path(&inv, &f.clean);
    assert_eq!(clean.files, FileStatus::Clean);
    assert_eq!(clean.branch_merged, Some(true));
    assert!(clean.risks.is_safe(), "{:?}", clean.risks);
    assert!(matches!(&clean.pr, PrLookup::Found(pr) if pr.number == 7));
    assert!(
        matches!(&clean.neon, NeonLink::Exists { branch } if branch.id == "br-preview-feat-clean")
    );
    assert_eq!(clean.last_commit.as_ref().unwrap().subject, "initial");

    let dirty = row_by_path(&inv, &f.dirty);
    assert!(dirty.is_current);
    assert!(matches!(dirty.files, FileStatus::Dirty(ref v) if v.len() == 1));
    assert_eq!(
        dirty.risks,
        set(&[Risk::Unmerged, Risk::Dirty, Risk::Current])
    );
    assert_eq!(
        dirty.neon,
        NeonLink::Missing {
            name: "preview/dirty".into()
        }
    );

    let locked = row_by_path(&inv, &f.locked);
    assert_eq!(locked.locked.as_deref(), Some("on usb"));
    assert_eq!(locked.risks, set(&[Risk::Unmerged, Risk::Locked]));
    assert_eq!(locked.pr, PrLookup::None);

    let gone = row_by_path(&inv, &f.gone);
    assert!(gone.prunable.is_some());
    assert_eq!(gone.files, FileStatus::Unreadable);
    assert_eq!(gone.risks, set(&[Risk::Prunable, Risk::Unmerged]));

    let detached = row_by_path(&inv, &f.detached);
    assert_eq!(detached.branch, None);
    assert_eq!(detached.neon, NeonLink::NoBranch);
    assert_eq!(detached.risks, set(&[Risk::Unmerged]));

    let master = row_by_path(&inv, &f.master);
    assert!(master.is_default_branch);
    assert_eq!(master.risks, set(&[Risk::Unmerged, Risk::DefaultBranch]));
}

#[test]
fn github_and_neon_failures_are_warnings() {
    let f = fixture();
    let runner = MixedRunner::new();
    runner.github_down();
    runner
        .fake
        .on_prefix(["neon"], Output::failure(1, "neon: unauthorized"));
    let inv = scan_worktrees(&runner, &f.t.repo, &config()).unwrap();
    assert_eq!(inv.warnings.len(), 2, "{:?}", inv.warnings);
    assert!(inv.warnings[0].starts_with("GitHub unavailable"));
    assert!(inv.warnings[1].contains("unauthorized"));
    let clean = row_by_path(&inv, &f.clean);
    assert_eq!(clean.pr, PrLookup::Unknown);
    assert!(matches!(clean.neon, NeonLink::Unknown { .. }));
    // No `origin/HEAD` and no GitHub: only main/master count as default.
    assert_eq!(inv.default_branch, None);
    assert_eq!(clean.branch_merged, None);
    assert!(clean.risks.contains(Risk::Unmerged));
    assert!(inv.rows[0].is_current);

    let not_configured = scan_worktrees(&runner, &f.t.repo, &Config::default()).unwrap();
    assert_eq!(not_configured.warnings.len(), 1);
    assert_eq!(
        row_by_path(&not_configured, &f.clean).neon,
        NeonLink::NotConfigured
    );
}

/// A plan for `paths` with default options.
fn plan_for(inv: &WorktreeInventory, paths: &[&Path]) -> Plan {
    let sel: Vec<_> = paths
        .iter()
        .map(|p| Selection::new(row_by_path(inv, p).id))
        .collect();
    build_plan(inv, &sel)
}

fn run(runner: &MixedRunner, t: &TestRepo, plan: &Plan) -> (Report, Vec<Event>) {
    let mut events = Vec::new();
    let git = Git::new(runner, &t.repo);
    let neon = Neon::new(runner);
    let report = execute(plan, &git, &neon, Some("proj"), &mut |e| events.push(e));
    (report, events)
}

#[test]
fn executor_removes_every_kind_and_deletes_branches() {
    let f = fixture();
    let t = &f.t;
    let unmerged = t.add_worktree("feat/unmerged", "unmerged");
    t.commit_file(&unmerged, "work");

    let runner = MixedRunner::new();
    runner.github_available();
    runner.neon_branches(&neon_json(&["preview/feat/clean", "preview/locked"]));
    runner
        .fake
        .on_prefix(["neon", "branches", "delete"], Output::ok(""));
    // Run from inside the worktree being removed: the executor uses the primary.
    let inv = scan_worktrees(&runner, &f.clean, &config()).unwrap();
    let plan = plan_for(&inv, &[&f.clean, &f.dirty, &f.locked, &f.gone, &unmerged]);
    assert_eq!(plan.confirmation, Confirmation::Phrase("remove current"));
    let forces: Vec<_> = plan
        .items
        .iter()
        .map(|i| (i.row.path.clone(), i.actions[0].clone()))
        .filter_map(|(p, a)| match a {
            Action::RemoveWorktree { force, .. } => Some((p, force)),
            _ => None,
        })
        .collect();
    assert!(forces.contains(&(f.dirty.clone(), 1)));
    assert!(forces.contains(&(f.locked.clone(), 2)));
    assert!(forces.contains(&(f.gone.clone(), 0)));
    assert!(forces.contains(&(f.clean.clone(), 0)));

    let (report, events) = run(&runner, t, &plan);
    assert_eq!((report.removed, report.failed), (5, 0), "{report:#?}");
    for path in [&f.clean, &f.dirty, &f.locked, &f.gone, &unmerged] {
        assert!(!t.has_worktree(path), "{} still listed", path.display());
        assert!(!path.exists());
    }
    for branch in ["feat/clean", "dirty", "locked", "gone", "feat/unmerged"] {
        assert!(!t.has_branch(branch), "{branch} still exists");
    }
    assert!(t.has_branch("main"));
    // -D for the unmerged branch, -d for the merged ones.
    let unmerged_item = plan.items.iter().find(|i| i.row.path == unmerged).unwrap();
    assert_eq!(
        unmerged_item.actions[1],
        Action::DeleteBranch {
            name: "feat/unmerged".into(),
            force: true
        }
    );
    let clean_item = plan.items.iter().find(|i| i.row.path == f.clean).unwrap();
    assert_eq!(
        clean_item.actions[1],
        Action::DeleteBranch {
            name: "feat/clean".into(),
            force: false
        }
    );
    // The current worktree goes last.
    assert_eq!(plan.items.last().unwrap().row.path, f.clean);
    // Neon deleted by id only.
    let deletes: Vec<_> = runner
        .fake
        .call_lines()
        .into_iter()
        .filter(|l| l.starts_with("neon branches delete"))
        .collect();
    assert_eq!(
        deletes,
        [
            "neon branches delete br-preview-locked --project-id proj",
            "neon branches delete br-preview-feat-clean --project-id proj",
        ]
    );
    assert!(matches!(events.first(), Some(Event::ItemStarted { .. })));
    assert!(matches!(
        events.last(),
        Some(Event::ItemFinished { ok: true, .. })
    ));
    runner.fake.assert_no_unexpected();
}

#[test]
fn executor_refuses_changed_head_and_new_risks() {
    let t = TestRepo::new();
    let moved = t.add_worktree("moved", "moved");
    let soiled = t.add_worktree("soiled", "soiled");
    let ok = t.add_worktree("ok", "ok");
    let runner = MixedRunner::new();
    runner.github_down();
    let inv = scan_worktrees(&runner, &t.repo, &Config::default()).unwrap();
    let plan = plan_for(&inv, &[&moved, &soiled, &ok]);

    t.commit_file(&moved, "late");
    std::fs::write(soiled.join("new"), "x").unwrap();
    let (report, events) = run(&runner, &t, &plan);
    assert_eq!((report.removed, report.failed), (1, 2), "{report:#?}");
    let refused: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Refused { reason, .. } => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(refused.len(), 2);
    assert!(refused[0].starts_with("HEAD changed"), "{refused:?}");
    assert_eq!(refused[1], "new risk since selection: dirty");
    assert!(t.has_worktree(&moved) && t.has_branch("moved"));
    assert!(t.has_worktree(&soiled) && t.has_branch("soiled"));
    assert!(!t.has_worktree(&ok) && !t.has_branch("ok"));
}

#[test]
fn executor_refuses_a_late_lock_and_a_tracked_change() {
    // Parity with the former tests/worktree-cleanup.sh mutations `lock` and `tracked`.
    let t = TestRepo::new();
    let locked = t.add_worktree("late-lock", "late-lock");
    let edited = t.add_worktree("edited", "edited");
    let runner = MixedRunner::new();
    runner.github_down();
    let inv = scan_worktrees(&runner, &t.repo, &Config::default()).unwrap();
    let plan = plan_for(&inv, &[&locked, &edited]);

    lock(&t, &locked);
    std::fs::write(edited.join("tracked"), "changed\n").unwrap();
    let (report, events) = run(&runner, &t, &plan);
    assert_eq!((report.removed, report.failed), (0, 2), "{report:#?}");
    // Inventory order: branch name, so `edited` comes first.
    let refused: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Refused { reason, .. } => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        refused,
        [
            "new risk since selection: dirty",
            "new risk since selection: locked"
        ]
    );
    assert!(t.has_worktree(&locked) && t.has_branch("late-lock"));
    assert!(t.has_worktree(&edited) && t.has_branch("edited"));
}

#[test]
fn executor_removes_a_worktree_whose_path_has_spaces_tabs_and_newlines() {
    // Parity with the former tests/worktree-cleanup.sh special path case.
    let t = TestRepo::new();
    let special = t.add_worktree("special", "worktree with spaces\tand\nnewlines\n");
    let runner = MixedRunner::new();
    runner.github_down();
    let inv = scan_worktrees(&runner, &t.repo, &Config::default()).unwrap();
    let plan = plan_for(&inv, &[&special]);
    let (report, _) = run(&runner, &t, &plan);
    assert_eq!((report.removed, report.failed), (1, 0), "{report:#?}");
    assert!(!special.exists());
    assert!(!t.has_worktree(&special));
    assert!(!t.has_branch("special"));
}

#[test]
fn executor_continues_after_failures() {
    let t = TestRepo::new();
    let first = t.add_worktree("first", "first");
    let dirty = t.add_worktree("second", "second");
    std::fs::write(dirty.join("untracked"), "x").unwrap();
    let third = t.add_worktree("third", "third");
    let runner = MixedRunner::new();
    runner.github_down();
    runner.neon_branches(&neon_json(&[
        "preview/first",
        "preview/second",
        "preview/third",
    ]));
    runner.fake.on(
        [
            "neon",
            "branches",
            "delete",
            "br-preview-first",
            "--project-id",
            "proj",
        ],
        Output::failure(1, "neon: boom"),
    );
    runner
        .fake
        .on_prefix(["neon", "branches", "delete"], Output::ok(""));
    let inv = scan_worktrees(&runner, &t.repo, &config()).unwrap();
    let mut plan = plan_for(&inv, &[&first, &dirty, &third]);
    // Tamper with the dirty item so git refuses: its branch and Neon actions are skipped.
    plan.items[1].actions[0] = Action::RemoveWorktree {
        path: dirty.clone(),
        force: 0,
    };

    let (report, _) = run(&runner, &t, &plan);
    assert_eq!((report.removed, report.failed), (2, 2), "{report:#?}");
    let first_report = &report.details[0];
    assert!(
        matches!(first_report.actions[2].1, ActionOutcome::Failed(ref e) if e.contains("boom"))
    );
    let second = &report.details[1];
    assert!(matches!(second.actions[0].1, ActionOutcome::Failed(_)));
    assert!(matches!(second.actions[1].1, ActionOutcome::Skipped(_)));
    assert!(matches!(second.actions[2].1, ActionOutcome::Skipped(_)));
    assert!(t.has_worktree(&dirty) && t.has_branch("second"));
    assert!(!report.details[2].failed());
    assert!(!t.has_worktree(&third) && !t.has_branch("third"));
    assert!(
        !runner
            .fake
            .call_lines()
            .contains(&"neon branches delete br-preview-second --project-id proj".to_owned())
    );
}

#[test]
fn git_worktree_remove_handles_a_missing_directory() {
    // The prunable choice of phase 3: plain `worktree remove` (no prune) works
    // when the directory is gone, and only drops that entry.
    let t = TestRepo::new();
    let a = t.add_worktree("a", "a");
    let b = t.add_worktree("b", "b");
    std::fs::remove_dir_all(&a).unwrap();
    std::fs::remove_dir_all(&b).unwrap();
    let git = Git::new(&t.runner, &t.repo);
    git.worktree_remove(&a, 0).unwrap();
    assert!(!t.has_worktree(&a));
    assert!(t.has_worktree(&b), "other prunable entries are kept");
}

fn run_cli(
    runner: &MixedRunner,
    cwd: &Path,
    config: Config,
    argv: &[&str],
) -> (anyhow::Result<Status>, String, String) {
    let cli = Cli::try_parse_from(argv).unwrap();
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
    (
        result,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn worktree_cleanup_list_end_to_end() {
    let t = TestRepo::new();
    let wt = t.add_worktree("feat/x", "with\ttab");
    let runner = MixedRunner::new();
    runner.github_down();
    let (result, out, err) = run_cli(
        &runner,
        &t.repo,
        Config::default(),
        &["progenes", "worktree", "cleanup", "--list"],
    );
    assert_eq!(result.unwrap(), Status::Success);
    assert!(
        err.starts_with("GitHub unavailable; PR status will be unknown."),
        "{err}"
    );
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "{out}");
    let header = lines[0];
    for (col, name) in [
        "BRANCH",
        "FILES",
        "AHEAD/BEHIND",
        "PR",
        "STATE",
        "RISK",
        "NEON",
        "LAST COMMIT",
        "PATH",
    ]
    .iter()
    .enumerate()
    {
        assert!(
            header.contains(name),
            "column {col} {name} missing: {header}"
        );
    }
    // Columns line up: PATH starts at the same offset on every line.
    let path_col = header.find("PATH").unwrap();
    assert_eq!(&lines[1][path_col..], t.repo.to_str().unwrap());
    let shown = wt.to_str().unwrap().replace('\t', "?");
    assert_eq!(&lines[2][path_col..], shown);
    assert!(lines[1].starts_with("main "));
    assert!(lines[2].starts_with("feat/x "));
    assert!(
        lines[2].contains(" ?  "),
        "PR unknown shows ?: {}",
        lines[2]
    );
    assert!(lines[2].contains("unmerged"));
    assert!(
        lines[1].contains(" blocked "),
        "primary shows blocked: {}",
        lines[1]
    );
}

#[test]
fn worktree_cleanup_json_end_to_end() {
    let t = TestRepo::new();
    t.add_worktree("feat/x", "x");
    let runner = MixedRunner::new();
    runner.github_down();
    let (result, out, err) = run_cli(
        &runner,
        &t.repo,
        Config::default(),
        &["progenes", "worktree", "cleanup", "--json"],
    );
    assert_eq!(result.unwrap(), Status::Success);
    assert_eq!(err, "", "warnings live in the JSON");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["warnings"].as_array().unwrap().len(), 1);
    let row = &json["rows"][1];
    assert_eq!(row["id"], 1);
    assert_eq!(row["branch"], "feat/x");
    assert_eq!(row["files"]["state"], "clean");
    assert_eq!(row["pr"]["kind"], "unknown");
    assert_eq!(row["neon"]["kind"], "not_configured");
    assert_eq!(row["risks"], serde_json::json!(["unmerged"]));
    assert_eq!(
        json["rows"][0]["risks"],
        serde_json::json!(["unmerged", "default-branch", "current", "primary"])
    );
}

#[test]
fn interactive_modes_need_a_terminal() {
    let t = TestRepo::new();
    let runner = MixedRunner::new();
    for argv in [
        &["progenes", "worktree", "cleanup"][..],
        &["progenes", "worktree", "cleanup", "--dry-run"],
        &["progenes", "db", "cleanup"],
        &["progenes", "db", "cleanup", "--dry-run"],
    ] {
        let (result, out, err) = run_cli(&runner, &t.repo, config(), argv);
        // Invalid usage (exit code 2); the message names the non-interactive forms.
        assert_eq!(result.unwrap(), Status::Usage);
        assert_eq!(out, "");
        assert!(err.contains("not a TTY"), "{err}");
        for flag in ["--select", "--list", "--json", "--dry-run"] {
            assert!(err.contains(flag), "{err}");
        }
    }
    // Checked before the inventory: nothing ran.
    assert_eq!(runner.fake.calls().len(), 0);
}

#[test]
fn db_cleanup_requires_a_project() {
    let t = TestRepo::new();
    let runner = MixedRunner::new();
    let (result, _, _) = run_cli(
        &runner,
        &t.repo,
        Config::default(),
        &["progenes", "db", "cleanup", "--list"],
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "NEON_PROJECT_ID not set in mise.toml"
    );
}

fn db_runner() -> MixedRunner {
    let runner = MixedRunner::new();
    runner.github_available();
    runner.set_pr("gone-merged", 3, "MERGED", "x");
    runner.set_pr("open-pr", 4, "OPEN", "x");
    runner.neon_branches(
        &serde_json::json!([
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
}

#[test]
fn db_cleanup_json_end_to_end() {
    let t = TestRepo::new();
    let wt = t.add_worktree("feat/x", "x");
    t.git(["branch", "local-only"]);
    let runner = db_runner();
    let (result, out, err) = run_cli(
        &runner,
        &t.repo,
        config(),
        &["progenes", "db", "cleanup", "--json"],
    );
    assert_eq!(result.unwrap(), Status::Success);
    assert_eq!(err, "");
    runner.fake.assert_no_unexpected();
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["warnings"], serde_json::json!([]));
    let rows = json["rows"].as_array().unwrap();
    let names: Vec<_> = rows
        .iter()
        .map(|r| r["branch"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "preview/old",
            "preview/open-pr",
            "preview/gone-merged",
            "preview/feat/x",
            "preview/local-only"
        ]
    );
    let by_name = |n: &str| rows.iter().find(|r| r["branch"]["name"] == n).unwrap();
    // No local branch, no PR: orphan.
    assert_eq!(by_name("preview/old")["orphan"], true);
    assert_eq!(by_name("preview/old")["pr"]["kind"], "none");
    assert_eq!(by_name("preview/gone-merged")["orphan"], true);
    assert_eq!(by_name("preview/gone-merged")["pr"]["pr"]["number"], 3);
    assert_eq!(by_name("preview/open-pr")["orphan"], false);
    let x = by_name("preview/feat/x");
    assert_eq!(x["git_branch"], "feat/x");
    assert_eq!(x["worktree"], wt.to_str().unwrap());
    assert_eq!(x["orphan"], false);
    assert_eq!(x["branch"]["id"], "br-wt");
    let local = by_name("preview/local-only");
    assert_eq!(local["git_branch"], "local-only");
    assert_eq!(local["worktree"], serde_json::Value::Null);
    assert_eq!(local["orphan"], false);
}

#[test]
fn db_cleanup_list_end_to_end() {
    let t = TestRepo::new();
    t.add_worktree("feat/x", "x");
    let runner = db_runner();
    let (result, out, _) = run_cli(
        &runner,
        &t.repo,
        config(),
        &["progenes", "db", "cleanup", "--list"],
    );
    assert_eq!(result.unwrap(), Status::Success);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 6, "{out}");
    assert!(lines[0].starts_with("BRANCH"));
    let orphan_col = lines[0].find("ORPHAN").unwrap();
    assert!(lines[1].starts_with("preview/old "));
    assert_eq!(&lines[1][orphan_col..], "yes");
    assert!(lines[1].contains("archived  2026-05-01"));
    let x = lines
        .iter()
        .find(|l| l.starts_with("preview/feat/x "))
        .unwrap();
    assert_eq!(&x[orphan_col..], "no");
    assert!(x.contains(" feat/x "));

    // GitHub down: PRs unknown, nothing is orphan, warning on stderr.
    let runner = MixedRunner::new();
    runner.github_down();
    runner.neon_branches(&neon_json(&["preview/zzz"]));
    let (result, out, err) = run_cli(
        &runner,
        &t.repo,
        config(),
        &["progenes", "db", "cleanup", "--list"],
    );
    assert_eq!(result.unwrap(), Status::Success);
    assert!(err.starts_with("GitHub unavailable"), "{err}");
    assert!(out.lines().nth(1).unwrap().ends_with("?   no"), "{out}");
}

#[test]
fn a_stale_origin_head_is_overridden_by_github_with_a_warning() {
    let t = TestRepo::new();
    t.git([
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/master",
    ]);
    let runner = MixedRunner::new();
    runner.github_available();
    runner.neon_branches(&neon_json(&[]));
    let inv = scan_worktrees(&runner, &t.repo, &config()).unwrap();
    assert_eq!(inv.default_branch.as_deref(), Some("main"));
    assert_eq!(inv.warnings.len(), 1, "{:?}", inv.warnings);
    assert!(inv.warnings[0].contains("origin/HEAD points to master"));
    assert!(inv.warnings[0].contains("git remote set-head origin --auto"));

    // Without GitHub, origin/HEAD is the fallback.
    let runner = MixedRunner::new();
    runner.github_down();
    runner.neon_branches(&neon_json(&[]));
    let inv = scan_worktrees(&runner, &t.repo, &config()).unwrap();
    assert_eq!(inv.default_branch.as_deref(), Some("master"));
    assert!(
        inv.warnings[0].starts_with("GitHub unavailable"),
        "{:?}",
        inv.warnings
    );
}
