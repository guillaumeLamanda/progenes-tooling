//! Neon branch deletion with retries while the project is locked.
//!
//! Neon runs one operation at a time per project: a deletion sent while
//! another is running fails with HTTP 423 ("locked"). Both `worktree cleanup`
//! (follow-ups) and `db cleanup` delete through [`delete_neon_branch`], which
//! retries such failures with a growing delay. Any other failure is returned
//! at once.

use std::time::Duration;

use crate::sys::neon::{Neon, is_locked_error};

/// Waits between attempts: 1 s, 2 s, 4 s, 8 s.
pub const RETRY_DELAYS: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// Attempts in all (the first one plus one per delay).
pub const MAX_ATTEMPTS: u32 = 5;

/// Sleeps for a duration: [`std::thread::sleep`] in production, a recorder in
/// tests. `Sync` because `worktree cleanup` deletes from a worker thread.
pub type Sleeper<'a> = dyn Fn(Duration) + Sync + 'a;

/// A locked failure about to be retried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeonRetry {
    /// Number of the next attempt (2..=[`MAX_ATTEMPTS`]).
    pub attempt: u32,
    pub max: u32,
    /// Wait before that attempt.
    pub delay: Duration,
    /// The locked failure.
    pub error: String,
}

/// `neon branches delete <id>`, retried after each delay of [`RETRY_DELAYS`]
/// while the failure is a lock ([`is_locked_error`]). `on_retry` is called
/// before each wait.
///
/// # Errors
///
/// The first failure that is not a lock, or the last one after
/// [`MAX_ATTEMPTS`] locked attempts.
pub fn delete_neon_branch(
    neon: &Neon<'_>,
    project: &str,
    id: &str,
    sleep: &Sleeper<'_>,
    on_retry: &mut dyn FnMut(&NeonRetry),
) -> anyhow::Result<()> {
    let mut attempt = 1;
    loop {
        let err = match neon.delete_by_id(project, id) {
            Ok(()) => return Ok(()),
            Err(err) => err,
        };
        if !is_locked_error(&err) {
            return Err(err);
        }
        let Some(&delay) = RETRY_DELAYS.get(usize::try_from(attempt - 1).unwrap_or(usize::MAX))
        else {
            return Err(err.context(format!(
                "Neon branch still locked after {MAX_ATTEMPTS} attempts"
            )));
        };
        attempt += 1;
        on_retry(&NeonRetry {
            attempt,
            max: MAX_ATTEMPTS,
            delay,
            error: format!("{err:#}"),
        });
        sleep(delay);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::sys::exec::{FakeRunner, Output};

    const DELETE: [&str; 6] = ["neon", "branches", "delete", "br-x", "--project-id", "p"];

    fn locked() -> Output {
        Output::failure(1, "ERROR: Request failed with status code 423 (Locked)")
    }

    fn run(fake: &FakeRunner) -> (anyhow::Result<()>, Vec<NeonRetry>, Vec<Duration>) {
        let slept = Mutex::new(Vec::new());
        let sleep = |d: Duration| slept.lock().unwrap().push(d);
        let mut retries = Vec::new();
        let result = delete_neon_branch(&Neon::new(fake), "p", "br-x", &sleep, &mut |r| {
            retries.push(r.clone());
        });
        (result, retries, slept.into_inner().unwrap())
    }

    #[test]
    fn retries_locked_failures_with_backoff() {
        let fake = FakeRunner::new();
        fake.on_once(DELETE, locked())
            .on_once(DELETE, locked())
            .on(DELETE, Output::ok(""));
        let (result, retries, slept) = run(&fake);
        result.unwrap();
        assert_eq!(fake.calls().len(), 3);
        assert_eq!(
            retries.iter().map(|r| r.attempt).collect::<Vec<_>>(),
            [2, 3]
        );
        assert!(
            retries
                .iter()
                .all(|r| r.max == 5 && r.error.contains("423"))
        );
        assert_eq!(slept, [Duration::from_secs(1), Duration::from_secs(2)]);
    }

    #[test]
    fn gives_up_after_five_locked_attempts() {
        let fake = FakeRunner::new();
        fake.on(DELETE, locked());
        let (result, retries, slept) = run(&fake);
        let text = format!("{:#}", result.unwrap_err());
        assert!(text.contains("still locked after 5 attempts"), "{text}");
        assert!(text.contains("423"), "{text}");
        assert_eq!(fake.calls().len(), 5);
        assert_eq!(retries.len(), 4);
        assert_eq!(slept, RETRY_DELAYS);
    }

    #[test]
    fn other_failures_are_not_retried() {
        let fake = FakeRunner::new();
        fake.on(DELETE, Output::failure(1, "neon: boom"));
        let (result, retries, slept) = run(&fake);
        assert!(format!("{:#}", result.unwrap_err()).contains("boom"));
        assert_eq!(fake.calls().len(), 1);
        assert!(retries.is_empty() && slept.is_empty());
    }
}
