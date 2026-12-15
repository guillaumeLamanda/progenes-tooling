//! Parallel worktree removal (`worktree cleanup --jobs N`, N > 1).
//!
//! The calling thread coordinates: it starts work in scoped threads, receives
//! their events and results through one channel, forwards the events to
//! [`Progress`] (the TUI is only drawn from this thread) and decides what
//! starts next. Guarantees:
//!
//! - at most `jobs` items are being re-checked/removed at once, started in
//!   plan order;
//! - follow-ups (local branch, then Neon deletion) of one item at a time, in a
//!   single lane: `git branch -d` contends on `packed-refs.lock` and Neon runs
//!   one operation per project. An item's follow-ups start as soon as its
//!   worktree is removed, unless another removed worktree shares its branch
//!   and is not removed yet (it would still have the branch checked out);
//! - the current worktree starts alone, once everything else finished;
//! - once [`Progress::stop`] is `true` nothing new starts; started items
//!   finish, follow-ups included.

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use super::{Ctx, Event, ItemReport, ItemRun, Progress};
use crate::plan::{Plan, PlanItem};

/// How long the coordinator waits for news before calling [`Progress::idle`].
const TICK: Duration = Duration::from_millis(100);

enum Msg {
    Event(Event),
    /// The worktree is removed; the follow-ups wait for the lane.
    Removed {
        index: usize,
        run: ItemRun,
    },
    Finished {
        index: usize,
        report: ItemReport,
    },
    /// A worker ended without reporting (it panicked).
    Lost {
        index: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Pending,
    Removing,
    /// Removed, follow-ups not started.
    Waiting,
    FollowingUp,
    Finished,
}

/// A worker's channel end; reports [`Msg::Lost`] if dropped before
/// [`Worker::finish`] (panic), so the coordinator never waits forever.
struct Worker {
    tx: Sender<Msg>,
    index: usize,
    reported: bool,
}

impl Worker {
    fn new(tx: Sender<Msg>, index: usize) -> Self {
        Self {
            tx,
            index,
            reported: false,
        }
    }

    fn emitter(&self) -> impl FnMut(Event) + use<> {
        let tx = self.tx.clone();
        move |event| {
            // The coordinator outlives every worker: send cannot fail.
            let _ = tx.send(Msg::Event(event));
        }
    }

    fn finish(mut self, msg: Msg) {
        self.reported = true;
        let _ = self.tx.send(msg);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if !self.reported {
            let _ = self.tx.send(Msg::Lost { index: self.index });
        }
    }
}

/// Re-check and worktree removal of `item`; its follow-ups too when there is
/// nothing to wait for (refused, removal failed, no follow-up).
fn remove(ctx: &Ctx<'_>, item: &PlanItem, worker: Worker) {
    let mut emit = worker.emitter();
    let mut run = ItemRun::begin(ctx, item, &mut emit);
    let split = item.actions.len().min(1);
    let (removal, follow_ups) = item.actions.split_at(split);
    run.run(ctx, removal, &mut emit);
    let index = worker.index;
    if run.removed() && !follow_ups.is_empty() {
        worker.finish(Msg::Removed { index, run });
    } else {
        run.run(ctx, follow_ups, &mut emit);
        let report = run.end(&mut emit);
        worker.finish(Msg::Finished { index, report });
    }
}

/// Follow-ups of `item` (everything after the worktree removal).
fn follow_up(ctx: &Ctx<'_>, item: &PlanItem, mut run: ItemRun, worker: Worker) {
    let mut emit = worker.emitter();
    run.run(ctx, item.actions.get(1..).unwrap_or_default(), &mut emit);
    let report = run.end(&mut emit);
    let index = worker.index;
    worker.finish(Msg::Finished { index, report });
}

/// Whether no other item on the branch of item `index` may still have it
/// checked out: each is removed (or past it), or will never start.
fn peers_done(plan: &Plan, states: &[State], index: usize, stopped: bool) -> bool {
    let Some(branch) = &plan.items[index].row.branch else {
        return true;
    };
    plan.items
        .iter()
        .zip(states)
        .enumerate()
        .all(|(j, (other, state))| {
            j == index
                || other.row.branch.as_ref() != Some(branch)
                || match state {
                    State::Pending => stopped,
                    State::Removing => false,
                    State::Waiting | State::FollowingUp | State::Finished => true,
                }
        })
}

/// Runs `plan` with up to `jobs` removals at once; returns the reports of the
/// started items in plan order and the number of items not started.
pub(super) fn run(
    plan: &Plan,
    ctx: &Ctx<'_>,
    jobs: usize,
    progress: &mut dyn Progress,
) -> (Vec<ItemReport>, usize) {
    let n = plan.items.len();
    let mut states = vec![State::Pending; n];
    let mut reports: Vec<Option<ItemReport>> = (0..n).map(|_| None).collect();
    // Removed items whose follow-ups wait, in removal order.
    let mut waiting: Vec<(usize, ItemRun)> = Vec::new();
    let mut next = 0;
    let mut removing = 0;
    let mut lane_busy = false;
    let mut current_started = false;
    let mut stopped = progress.stop();
    let (tx, rx) = mpsc::channel();

    thread::scope(|scope| {
        loop {
            // Removals, in plan order.
            while !stopped && next < n && removing < jobs && !current_started {
                let item = &plan.items[next];
                if item.row.is_current {
                    // Alone, after everything else.
                    if removing > 0 || lane_busy || !waiting.is_empty() {
                        break;
                    }
                    current_started = true;
                }
                let worker = Worker::new(tx.clone(), next);
                scope.spawn(move || remove(ctx, item, worker));
                states[next] = State::Removing;
                removing += 1;
                next += 1;
            }
            // The follow-up lane: one item at a time.
            if !lane_busy && !waiting.is_empty() {
                let ready = waiting
                    .iter()
                    .position(|(index, _)| peers_done(plan, &states, *index, stopped))
                    // Nothing else can move: never wait forever.
                    .or((removing == 0).then_some(0));
                if let Some(pos) = ready {
                    let (index, run) = waiting.remove(pos);
                    states[index] = State::FollowingUp;
                    lane_busy = true;
                    let item = &plan.items[index];
                    let worker = Worker::new(tx.clone(), index);
                    scope.spawn(move || follow_up(ctx, item, run, worker));
                }
            }
            if removing == 0 && !lane_busy && waiting.is_empty() && (stopped || next == n) {
                break;
            }
            match rx.recv_timeout(TICK) {
                Ok(Msg::Event(event)) => progress.event(event),
                Ok(Msg::Removed { index, run }) => {
                    removing -= 1;
                    states[index] = State::Waiting;
                    waiting.push((index, run));
                }
                Ok(Msg::Finished { index, report }) => {
                    release(&mut states, index, &mut removing, &mut lane_busy);
                    reports[index] = Some(report);
                }
                Ok(Msg::Lost { index }) => {
                    release(&mut states, index, &mut removing, &mut lane_busy);
                    let item = &plan.items[index];
                    let reason = "internal error: the worker stopped unexpectedly".to_owned();
                    progress.event(Event::Refused {
                        id: item.row.id,
                        reason: reason.clone(),
                    });
                    progress.event(Event::ItemFinished {
                        id: item.row.id,
                        ok: false,
                    });
                    reports[index] = Some(ItemReport {
                        id: item.row.id,
                        path: item.row.path.clone(),
                        refused: Some(reason),
                        actions: Vec::new(),
                    });
                }
                Err(RecvTimeoutError::Timeout) => progress.idle(),
                // `tx` lives here: never disconnected.
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if !stopped && progress.stop() {
                stopped = true;
            }
        }
    });
    let not_run = states.iter().filter(|s| **s == State::Pending).count();
    (reports.into_iter().flatten().collect(), not_run)
}

/// Frees the slot (removal or lane) item `index` held and marks it finished.
fn release(states: &mut [State], index: usize, removing: &mut usize, lane_busy: &mut bool) {
    match states[index] {
        State::Removing => *removing -= 1,
        State::FollowingUp => *lane_busy = false,
        State::Pending | State::Waiting | State::Finished => {}
    }
    states[index] = State::Finished;
}
