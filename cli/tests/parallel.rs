//! Parallel worktree removal (`execute_with`, jobs > 1) against real
//! temporary repositories, `neon` scripted. Parallelism and serialization are
//! proven with a probing runner (a barrier on `git worktree remove`, and an
//! in-flight counter on follow-ups), not with timings.

mod common;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use common::{MixedRunner, TestRepo};
use progenes_cli::config::Config;
use progenes_cli::execute::{ActionOutcome, Event, ExecOptions, Progress, Report, execute_with};
use progenes_cli::model::worktree::{WorktreeInventory, scan_worktrees};
use progenes_cli::plan::{Action, Plan, Selection, build_plan};
use progenes_cli::sys::exec::{Cmd, Output, Runner};
use progenes_cli::sys::git::Git;
use progenes_cli::sys::neon::Neon;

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

/// A barrier that releases every `size` arrivals, giving up after `timeout`
/// (then `timed_out` is set) so a sequential executor fails instead of hanging.
struct Gate {
    size: usize,
    timeout: Duration,
    state: Mutex<(usize, usize)>, // (arrived, generation)
    cv: Condvar,
    timed_out: AtomicBool,
}

impl Gate {
    fn new(size: usize) -> Self {
        Self {
            size,
            timeout: Duration::from_secs(10),
            state: Mutex::new((0, 0)),
            cv: Condvar::new(),
            timed_out: AtomicBool::new(false),
        }
    }

    fn wait(&self) {
        let mut state = self.state.lock().unwrap();
        let generation = state.1;
        state.0 += 1;
        if state.0 == self.size {
            *state = (0, generation + 1);
            self.cv.notify_all();
            return;
        }
        let (mut state, result) = self
            .cv
            .wait_timeout_while(state, self.timeout, |s| s.1 == generation)
            .unwrap();
        if result.timed_out() {
            self.timed_out.store(true, Ordering::SeqCst);
            state.0 -= 1;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Remove,
    FollowUp,
    Other,
}

fn kind(cmd: &Cmd) -> Kind {
    let args: Vec<String> = cmd
        .get_args()
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let has = |pair: [&str; 2]| args.windows(2).any(|w| w[0] == pair[0] && w[1] == pair[1]);
    match cmd.program().to_string_lossy().as_ref() {
        "git" if has(["worktree", "remove"]) => Kind::Remove,
        "git" if has(["branch", "-d"]) || has(["branch", "-D"]) => Kind::FollowUp,
        "neon" if has(["branches", "delete"]) => Kind::FollowUp,
        _ => Kind::Other,
    }
}

/// [`MixedRunner`] that logs the start and end of removals and follow-ups,
/// tracks how many of each run at once, can hold removals on a [`Gate`], and
/// can slow down the removal of one path.
struct Probe {
    inner: MixedRunner,
    gate: Option<Gate>,
    slow: Option<PathBuf>,
    log: Mutex<Vec<String>>,
    removing: AtomicUsize,
    max_removing: AtomicUsize,
    following: AtomicUsize,
    max_following: AtomicUsize,
}

impl Probe {
    fn new(inner: MixedRunner) -> Self {
        Self {
            inner,
            gate: None,
            slow: None,
            log: Mutex::new(Vec::new()),
            removing: AtomicUsize::new(0),
            max_removing: AtomicUsize::new(0),
            following: AtomicUsize::new(0),
            max_following: AtomicUsize::new(0),
        }
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn position(&self, entry: &str) -> usize {
        self.log()
            .iter()
            .position(|l| l == entry)
            .unwrap_or_else(|| panic!("{entry:?} not in {:#?}", self.log()))
    }
}

impl Runner for Probe {
    fn run(&self, cmd: &Cmd) -> anyhow::Result<Output> {
        let kind = kind(cmd);
        let (count, max) = match kind {
            Kind::Remove => (&self.removing, &self.max_removing),
            Kind::FollowUp => (&self.following, &self.max_following),
            Kind::Other => return self.inner.run(cmd),
        };
        let line = cmd.to_string();
        self.log.lock().unwrap().push(format!("start {line}"));
        let now = count.fetch_add(1, Ordering::SeqCst) + 1;
        max.fetch_max(now, Ordering::SeqCst);
        if kind == Kind::Remove {
            if let Some(gate) = &self.gate {
                gate.wait();
            }
            if let Some(slow) = &self.slow
                && line.ends_with(&*slow.to_string_lossy())
            {
                std::thread::sleep(Duration::from_millis(300));
            }
        } else {
            // Widens the window in which an overlapping follow-up would be seen.
            std::thread::sleep(Duration::from_millis(20));
        }
        let out = self.inner.run(cmd);
        count.fetch_sub(1, Ordering::SeqCst);
        self.log.lock().unwrap().push(format!("end {line}"));
        out
    }
}

/// Records events; raises `stop` once `stop_when` matched an event.
struct Recorder {
    events: Vec<Event>,
    stop_when: fn(&Event) -> bool,
    stopped: bool,
}

impl Recorder {
    fn new() -> Self {
        Self {
            events: Vec::new(),
            stop_when: |_| false,
            stopped: false,
        }
    }
}

impl Progress for Recorder {
    fn event(&mut self, event: Event) {
        self.stopped |= (self.stop_when)(&event);
        self.events.push(event);
    }

    fn stop(&mut self) -> bool {
        self.stopped
    }
}

fn no_sleep(_: Duration) {}

fn plan_all(inv: &WorktreeInventory) -> Plan {
    let sel: Vec<_> = inv
        .rows
        .iter()
        .filter(|r| !r.is_primary)
        .map(|r| Selection::new(r.id))
        .collect();
    build_plan(inv, &sel)
}

fn execute(
    probe: &Probe,
    repo: &Path,
    plan: &Plan,
    jobs: usize,
    sleep: &(dyn Fn(Duration) + Sync),
    progress: &mut Recorder,
) -> Report {
    let git = Git::new(probe, repo);
    let neon = Neon::new(probe);
    execute_with(
        plan,
        &git,
        &neon,
        Some("proj"),
        ExecOptions { jobs, sleep },
        progress,
    )
}

/// `n` worktrees `w0`… on branches `feat/w0`…, Neon branches for each,
/// deletions succeed.
fn repo_with(n: usize) -> (TestRepo, Vec<PathBuf>, MixedRunner) {
    let t = TestRepo::new();
    let paths: Vec<PathBuf> = (0..n)
        .map(|i| t.add_worktree(&format!("feat/w{i}"), &format!("w{i}")))
        .collect();
    let names: Vec<String> = (0..n).map(|i| format!("preview/feat/w{i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let runner = MixedRunner::new();
    runner.github_down();
    runner.neon_branches(&neon_json(&names));
    (t, paths, runner)
}

fn neon_deletes(probe: &Probe) -> Vec<String> {
    let mut deletes: Vec<String> = probe
        .inner
        .fake
        .call_lines()
        .into_iter()
        .filter(|l| l.starts_with("neon branches delete"))
        .collect();
    deletes.sort();
    deletes
}

#[test]
fn six_worktrees_removed_three_at_a_time_with_serialized_follow_ups() {
    let (t, paths, runner) = repo_with(6);
    runner
        .fake
        .on_prefix(["neon", "branches", "delete"], Output::ok(""));
    let mut probe = Probe::new(runner);
    probe.gate = Some(Gate::new(3));
    let inv = scan_worktrees(&probe, &t.repo, &config()).unwrap();
    let plan = plan_all(&inv);
    assert_eq!(plan.items.len(), 6);

    let mut progress = Recorder::new();
    let report = execute(&probe, &t.repo, &plan, 3, &no_sleep, &mut progress);

    let gate = probe.gate.as_ref().unwrap();
    assert!(
        !gate.timed_out.load(Ordering::SeqCst),
        "removals did not run 3 at a time"
    );
    assert_eq!(probe.max_removing.load(Ordering::SeqCst), 3);
    assert_eq!(
        probe.max_following.load(Ordering::SeqCst),
        1,
        "branch and Neon deletions overlapped"
    );
    assert_eq!((report.removed, report.failed, report.not_run), (6, 0, 0));
    assert_eq!(report.branches_deleted(), 6);
    assert_eq!(report.neon_deleted(), 6);
    // Plan order, whatever the completion order.
    let ids: Vec<usize> = report.details.iter().map(|d| d.id).collect();
    let planned: Vec<usize> = plan.items.iter().map(|i| i.row.id).collect();
    assert_eq!(ids, planned);
    for (i, path) in paths.iter().enumerate() {
        assert!(!t.has_worktree(path));
        assert!(!t.has_branch(&format!("feat/w{i}")));
    }
    let expected: Vec<String> = (0..6)
        .map(|i| format!("neon branches delete br-preview-feat-w{i} --project-id proj"))
        .collect();
    assert_eq!(neon_deletes(&probe), expected, "by id, once each");
    // Every item's events are complete and in order.
    for item in &plan.items {
        let id = item.row.id;
        let mine: Vec<&Event> = progress
            .events
            .iter()
            .filter(|e| event_id(e) == id)
            .collect();
        assert!(matches!(mine.first(), Some(Event::ItemStarted { .. })));
        assert!(matches!(
            mine.last(),
            Some(Event::ItemFinished { ok: true, .. })
        ));
    }
    probe.inner.fake.assert_no_unexpected();
}

fn event_id(event: &Event) -> usize {
    match event {
        Event::ItemStarted { id, .. }
        | Event::Refused { id, .. }
        | Event::ActionStarted { id, .. }
        | Event::ActionDone { id, .. }
        | Event::ActionFailed { id, .. }
        | Event::ActionSkipped { id, .. }
        | Event::Retrying { id, .. }
        | Event::ItemFinished { id, .. } => *id,
    }
}

#[test]
fn the_current_worktree_is_removed_last_and_alone() {
    let (t, paths, runner) = repo_with(4);
    runner
        .fake
        .on_prefix(["neon", "branches", "delete"], Output::ok(""));
    let probe = Probe::new(runner);
    // Run from inside w1: it is the current worktree.
    let inv = scan_worktrees(&probe, &paths[1], &config()).unwrap();
    let plan = plan_all(&inv);
    assert!(plan.items.last().unwrap().row.is_current);
    let current = plan.items.last().unwrap().row.id;

    let mut progress = Recorder::new();
    let report = execute(&probe, &paths[1], &plan, 4, &no_sleep, &mut progress);
    assert_eq!((report.removed, report.failed), (4, 0));

    let started = progress
        .events
        .iter()
        .position(|e| matches!(e, Event::ItemStarted { id, .. } if *id == current))
        .unwrap();
    let others_finished = progress
        .events
        .iter()
        .rposition(|e| matches!(e, Event::ItemFinished { id, .. } if *id != current))
        .unwrap();
    assert!(others_finished < started, "{:#?}", progress.events);
    // In the runner too: nothing else in flight when its removal starts.
    let log = probe.log();
    let start = probe.position(&format!(
        "start git -C {} worktree remove -- {}",
        t.repo.display(),
        paths[1].display()
    ));
    let starts = log[..start]
        .iter()
        .filter(|l| l.starts_with("start"))
        .count();
    let ends = log[..start].iter().filter(|l| l.starts_with("end")).count();
    assert_eq!(starts, ends, "something still running: {log:#?}");
    assert!(!t.has_worktree(&paths[1]) && !t.has_branch("feat/w1"));
}

#[test]
fn a_shared_branch_is_deleted_once_after_both_worktrees() {
    let t = TestRepo::new();
    let a = t.add_worktree("shared", "a");
    let b = t.root.join("b");
    t.git([
        OsStr::new("worktree"),
        OsStr::new("add"),
        OsStr::new("--quiet"),
        OsStr::new("--force"),
        b.as_os_str(),
        OsStr::new("shared"),
    ]);
    let runner = MixedRunner::new();
    runner.github_down();
    runner.neon_branches(&neon_json(&["preview/shared"]));
    runner
        .fake
        .on_prefix(["neon", "branches", "delete"], Output::ok(""));
    let mut probe = Probe::new(runner);
    let inv = scan_worktrees(&probe, &t.repo, &config()).unwrap();
    let plan = plan_all(&inv);
    assert_eq!(plan.items.len(), 2);
    let first = &plan.items[0].row.path;
    let last = &plan.items[1].row.path;
    assert_eq!(
        plan.items[0].actions.len(),
        1,
        "follow-ups go with the last"
    );
    assert_eq!(plan.items[1].actions.len(), 3);
    // The first one removes slowly: the last one's follow-ups must wait.
    probe.slow = Some(first.clone());

    let mut progress = Recorder::new();
    let report = execute(&probe, &t.repo, &plan, 2, &no_sleep, &mut progress);
    assert_eq!((report.removed, report.failed), (2, 0), "{report:#?}");
    assert_eq!(report.branches_deleted(), 1);
    assert_eq!(report.neon_deleted(), 1);
    assert!(!t.has_worktree(&a) && !t.has_worktree(&b) && !t.has_branch("shared"));

    let repo = t.repo.display();
    let branch = probe.position(&format!("start git -C {repo} branch -D -- shared"));
    for path in [first, last] {
        let end = probe.position(&format!(
            "end git -C {repo} worktree remove -- {}",
            path.display()
        ));
        assert!(end < branch, "{:#?}", probe.log());
    }
    let branch_calls = probe
        .log()
        .iter()
        .filter(|l| l.starts_with("start git") && l.contains(" branch -"))
        .count();
    assert_eq!(branch_calls, 1);
    assert_eq!(
        neon_deletes(&probe),
        ["neon branches delete br-preview-shared --project-id proj"]
    );
}

#[test]
fn a_locked_neon_project_is_retried_with_backoff() {
    let (t, _paths, runner) = repo_with(3);
    let delete = [
        "neon",
        "branches",
        "delete",
        "br-preview-feat-w1",
        "--project-id",
        "proj",
    ];
    let locked = || Output::failure(1, "ERROR: Request failed with status code 423 (Locked)");
    runner
        .fake
        .on_once(delete, locked())
        .on_once(delete, locked())
        .on_prefix(["neon", "branches", "delete"], Output::ok(""));
    let probe = Probe::new(runner);
    let inv = scan_worktrees(&probe, &t.repo, &config()).unwrap();
    let plan = plan_all(&inv);
    let slept = Mutex::new(Vec::new());
    let sleep = |d: Duration| slept.lock().unwrap().push(d);

    let mut progress = Recorder::new();
    let report = execute(&probe, &t.repo, &plan, 3, &sleep, &mut progress);
    assert_eq!((report.removed, report.failed), (3, 0), "{report:#?}");
    assert_eq!(report.neon_deleted(), 3);
    let retries: Vec<(u32, u32)> = progress
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Retrying { attempt, max, .. } => Some((*attempt, *max)),
            _ => None,
        })
        .collect();
    assert_eq!(retries, [(2, 5), (3, 5)]);
    assert_eq!(
        *slept.lock().unwrap(),
        [Duration::from_secs(1), Duration::from_secs(2)]
    );
    assert_eq!(
        probe
            .inner
            .fake
            .call_lines()
            .iter()
            .filter(|l| l.contains("delete br-preview-feat-w1 "))
            .count(),
        3
    );
}

#[test]
fn a_neon_project_locked_for_good_fails_the_item() {
    let (t, _paths, runner) = repo_with(2);
    runner.fake.on_prefix(
        ["neon", "branches", "delete", "br-preview-feat-w0"],
        Output::failure(1, "project is locked"),
    );
    runner
        .fake
        .on_prefix(["neon", "branches", "delete"], Output::ok(""));
    let probe = Probe::new(runner);
    let inv = scan_worktrees(&probe, &t.repo, &config()).unwrap();
    let plan = plan_all(&inv);
    let slept = Mutex::new(Vec::new());
    let sleep = |d: Duration| slept.lock().unwrap().push(d);

    let mut progress = Recorder::new();
    let report = execute(&probe, &t.repo, &plan, 2, &sleep, &mut progress);
    assert_eq!((report.removed, report.failed), (2, 1));
    let failed = report
        .details
        .iter()
        .flat_map(|d| &d.actions)
        .find_map(|(a, o)| match (a, o) {
            (Action::DeleteNeonBranch { .. }, ActionOutcome::Failed(e)) => Some(e.clone()),
            _ => None,
        })
        .unwrap();
    assert!(failed.contains("still locked after 5 attempts"), "{failed}");
    assert_eq!(slept.lock().unwrap().len(), 4);
}

#[test]
fn stopping_lets_started_items_finish_and_starts_nothing_else() {
    let (t, paths, runner) = repo_with(4);
    runner
        .fake
        .on_prefix(["neon", "branches", "delete"], Output::ok(""));
    let probe = Probe::new(runner);
    let inv = scan_worktrees(&probe, &t.repo, &config()).unwrap();
    let plan = plan_all(&inv);

    let mut progress = Recorder::new();
    // Raised as soon as the first worktree is removed: both started items
    // (jobs 2) are in flight then.
    progress.stop_when = |e| {
        matches!(
            e,
            Event::ActionDone {
                action: Action::RemoveWorktree { .. },
                ..
            }
        )
    };
    let report = execute(&probe, &t.repo, &plan, 2, &no_sleep, &mut progress);
    assert_eq!((report.removed, report.failed, report.not_run), (2, 0, 2));
    assert_eq!(
        report.branches_deleted(),
        2,
        "follow-ups of started items ran"
    );
    assert_eq!(report.neon_deleted(), 2);
    let ids: Vec<usize> = report.details.iter().map(|d| d.id).collect();
    assert_eq!(ids, [plan.items[0].row.id, plan.items[1].row.id]);
    assert!(!t.has_worktree(&paths[0]) && !t.has_worktree(&paths[1]));
    assert!(t.has_worktree(&paths[2]) && t.has_worktree(&paths[3]));
    assert!(t.has_branch("feat/w2") && t.has_branch("feat/w3"));
}
