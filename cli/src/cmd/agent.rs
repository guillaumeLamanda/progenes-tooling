//! Pieces shared by the non-interactive runs of `worktree cleanup` and
//! `db cleanup` (agent mode, `skills/progenes/references/cli-contract.md`): the confirmation rule for
//! `--yes` / `--confirm`, the no-terminal error, and the stop flag fed by
//! signals.

use serde::Serialize;

use super::interactive::SignalFlags;
use super::outcome::Failure;
use super::{ConfirmArgs, Status};
use crate::model::risk::Confirmation;

/// The plan's confirmation as given on the command line.
#[must_use]
pub fn confirm_hint(required: Confirmation) -> String {
    match required {
        Confirmation::None => "nothing to confirm".to_owned(),
        Confirmation::Yes => "--yes".to_owned(),
        Confirmation::Phrase(phrase) => format!("--confirm \"{phrase}\""),
    }
}

/// Checks `args` against the confirmation the plan requires (the same one
/// the TUI asks for): `y` → `--yes` (or any `--confirm`, a phrase being a
/// stronger confirmation); a phrase → `--confirm` with exactly that phrase
/// (`--yes` is not enough).
///
/// # Errors
///
/// Why the confirmation is refused.
pub fn check_confirmation(required: Confirmation, args: &ConfirmArgs) -> Result<(), String> {
    let given = args.confirm.as_deref();
    match required {
        Confirmation::None => Ok(()),
        Confirmation::Yes if args.yes || given.is_some() => Ok(()),
        Confirmation::Yes => Err("confirmation required: rerun with --yes".to_owned()),
        Confirmation::Phrase(phrase) => match given {
            Some(text) if text == phrase => Ok(()),
            Some(_) => Err(format!(
                "the confirmation phrase does not match: rerun with --confirm \"{phrase}\""
            )),
            None if args.yes => Err(format!(
                "--yes is not enough for this plan: rerun with --confirm \"{phrase}\""
            )),
            None => Err(format!(
                "confirmation required: rerun with --confirm \"{phrase}\""
            )),
        },
    }
}

/// The refusal of a run whose confirmation is missing or wrong (exit code
/// 2): `kind: "confirmation_required"`, with `confirmation` and the `risks`
/// of each item. `lines` (one per item) follow `reason` in the message.
#[must_use]
pub fn confirmation_refused(
    reason: &str,
    required: Confirmation,
    lines: &[String],
    risks: impl Serialize,
) -> Failure {
    let mut message = format!("{reason}; nothing was changed");
    for line in lines {
        message.push_str("\n  ");
        message.push_str(line);
    }
    Failure::usage("confirmation_required", message)
        .with("confirmation", required)
        .with("risks", risks)
}

/// An interactive run without a terminal (exit code 2, `kind: "no_tty"`).
#[must_use]
pub fn no_tty(err: anyhow::Error) -> Failure {
    Failure {
        status: Status::Usage,
        ..Failure::from_error("no_tty", err)
    }
}

/// `--dry-run --json` without a selection: the interactive dry run has no
/// JSON output (exit code 2).
#[must_use]
pub fn dry_run_json_needs_selection(selection: &str) -> Failure {
    Failure::usage(
        "usage",
        format!(
            "--dry-run --json needs a selection ({selection}); --json alone prints the inventory"
        ),
    )
}

/// Stops a run before the next item when a signal arrives. Without
/// handlers (registration failed), signals keep their default behaviour.
pub struct StopOnSignal(Option<SignalFlags>);

impl StopOnSignal {
    #[must_use]
    pub fn install() -> Self {
        Self(SignalFlags::install().ok())
    }

    /// The signal received, if any.
    #[must_use]
    pub fn signal(&self) -> Option<i32> {
        self.0.as_ref().and_then(SignalFlags::peek)
    }

    /// Whether a signal arrived.
    #[must_use]
    pub fn stop(&self) -> bool {
        self.signal().is_some()
    }
}

/// The status of a finished run.
#[must_use]
pub fn run_status(interrupted: Option<i32>, failed: bool) -> Status {
    match interrupted {
        Some(signal) => Status::Interrupted(signal),
        None if failed => Status::Failed,
        None => Status::Success,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(yes: bool, confirm: Option<&str>) -> ConfirmArgs {
        ConfirmArgs {
            yes,
            confirm: confirm.map(str::to_owned),
        }
    }

    #[test]
    fn confirmation_rule() {
        let phrase = Confirmation::Phrase("discard changes");
        assert!(check_confirmation(Confirmation::Yes, &args(true, None)).is_ok());
        assert!(check_confirmation(Confirmation::Yes, &args(false, Some("x"))).is_ok());
        assert!(check_confirmation(Confirmation::Yes, &args(false, None)).is_err());
        assert!(check_confirmation(phrase, &args(false, Some("discard changes"))).is_ok());
        for refused in [
            args(true, None),
            args(false, None),
            args(false, Some("discard change")),
            args(false, Some("Discard changes")),
        ] {
            let reason = check_confirmation(phrase, &refused).unwrap_err();
            assert!(reason.contains("--confirm \"discard changes\""), "{reason}");
        }
        assert!(check_confirmation(Confirmation::None, &args(false, None)).is_ok());
    }

    #[test]
    fn refusal_carries_confirmation_and_risks() {
        let failure = confirmation_refused(
            "confirmation required",
            Confirmation::Phrase("remove locked"),
            &["a: locked".to_owned()],
            vec![serde_json::json!({"risks": ["locked"]})],
        );
        assert_eq!(failure.status, Status::Usage);
        assert_eq!(failure.kind, "confirmation_required");
        assert_eq!(
            failure.details["confirmation"],
            serde_json::json!({"kind": "phrase", "phrase": "remove locked"})
        );
        assert_eq!(
            failure.message(),
            "confirmation required; nothing was changed\n  a: locked"
        );
    }
}
