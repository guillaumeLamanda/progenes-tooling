//! How a command ends, shared by every command: typed failures and the JSON
//! contract of `--json` (exactly one document on stdout, an error included).
//!
//! A handler returns `Result<R, Failure>` and hands it to [`finish`], or
//! returns a [`Failure`] (or any error) through `anyhow`: [`crate::cmd::run`]
//! turns whatever escapes into the same error document under `--json`.

use std::fmt;

use anyhow::{Context as _, anyhow};
use serde::Serialize;
use serde_json::{Map, Value};

use super::{Context, Status};

/// Kind of an error that carries no [`Failure`] tag.
pub const UNTAGGED: &str = "error";

/// An error with a stable `snake_case` kind for the JSON error document,
/// the exit status it gives, and extra fields for that document.
#[derive(Debug)]
pub struct Failure {
    /// `config`, `git`, `detached_head`, `refused`, `not_found`, `neon`,
    /// `vercel`, `connection_string`, `env_file`, `output`, `usage`,
    /// `no_tty`, `invalid_selection`, `confirmation_required`, …
    pub kind: &'static str,
    pub error: anyhow::Error,
    /// [`Status::Failed`] (exit code 1) or [`Status::Usage`] (exit code 2).
    pub status: Status,
    /// Extra fields of the `error` object, next to `kind` and `message`.
    pub details: Map<String, Value>,
}

impl Failure {
    /// A failure (exit code 1).
    pub fn new(kind: &'static str, message: impl fmt::Display) -> Self {
        Self::from_error(kind, anyhow!("{message}"))
    }

    /// An invalid use of the command (exit code 2): bad arguments, missing
    /// or wrong confirmation, interactive mode without a terminal.
    pub fn usage(kind: &'static str, message: impl fmt::Display) -> Self {
        Self {
            status: Status::Usage,
            ..Self::new(kind, message)
        }
    }

    /// Tags `error` (exit code 1).
    #[must_use]
    pub fn from_error(kind: &'static str, error: anyhow::Error) -> Self {
        Self {
            kind,
            error,
            status: Status::Failed,
            details: Map::new(),
        }
    }

    /// Adds the field `key` to the JSON error object.
    #[must_use]
    pub fn with(mut self, key: &str, value: impl Serialize) -> Self {
        let value = serde_json::to_value(value).unwrap_or(Value::Null);
        self.details.insert(key.to_owned(), value);
        self
    }

    /// The message: the error with its context chain.
    #[must_use]
    pub fn message(&self) -> String {
        format!("{:#}", self.error)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for Failure {}

/// Tags an error with its [`Failure::kind`].
pub trait KindExt<T> {
    /// # Errors
    ///
    /// The original error, tagged (exit code 1).
    fn kind(self, kind: &'static str) -> Result<T, Failure>;
}

impl<T, E: Into<anyhow::Error>> KindExt<T> for Result<T, E> {
    fn kind(self, kind: &'static str) -> Result<T, Failure> {
        self.map_err(|e| Failure::from_error(kind, e.into()))
    }
}

/// Prints the outcome of a command: the report as JSON on stdout (`json`),
/// or through `human`. A failure goes through [`fail`].
///
/// # Errors
///
/// When writing fails, or the failure without `--json` (see [`fail`]).
pub fn finish<R: Serialize>(
    ctx: &mut Context<'_>,
    json: bool,
    result: Result<R, Failure>,
    human: impl FnOnce(&R, &mut Context<'_>) -> anyhow::Result<()>,
    status: impl FnOnce(&R) -> Status,
) -> anyhow::Result<Status> {
    match result {
        Ok(report) => {
            if json {
                write_json(ctx.out, &report)?;
            } else {
                human(&report, ctx)?;
            }
            Ok(status(&report))
        }
        Err(failure) => fail(ctx, json, failure),
    }
}

/// Reports `failure`. Under `--json`: `error: …` on stderr and the error
/// document on stdout, then the failure's status. Without `--json`: a usage
/// failure prints `error: …` on stderr and gives [`Status::Usage`]; any
/// other failure is returned so `main` prints it (exit code 1).
///
/// # Errors
///
/// When writing fails, or the (non-usage) failure without `--json`.
pub fn fail(ctx: &mut Context<'_>, json: bool, failure: Failure) -> anyhow::Result<Status> {
    if json {
        write_error(ctx.out, ctx.err, &failure)?;
        return Ok(failure.status);
    }
    if failure.status == Status::Usage {
        writeln!(ctx.err, "error: {}", failure.message())?;
        return Ok(Status::Usage);
    }
    Err(failure.error)
}

/// Turns an error that escaped a handler into its outcome ([`fail`]); an
/// untagged error becomes kind [`UNTAGGED`] under `--json`.
///
/// # Errors
///
/// As [`fail`].
pub fn fail_any(ctx: &mut Context<'_>, json: bool, err: anyhow::Error) -> anyhow::Result<Status> {
    match err.downcast::<Failure>() {
        Ok(failure) => fail(ctx, json, failure),
        Err(err) if json => fail(ctx, json, Failure::from_error(UNTAGGED, err)),
        Err(err) => Err(err),
    }
}

/// `error: …` on `err`, then `{"error": {"kind", "message", …details}}` on
/// `out`.
///
/// # Errors
///
/// When writing fails.
pub fn write_error(
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
    failure: &Failure,
) -> anyhow::Result<()> {
    let message = failure.message();
    writeln!(err, "error: {message}")?;
    let mut body = Map::new();
    body.insert("kind".to_owned(), Value::from(failure.kind));
    body.insert("message".to_owned(), Value::from(message));
    for (key, value) in &failure.details {
        body.insert(key.clone(), value.clone());
    }
    let mut doc = Map::new();
    doc.insert("error".to_owned(), Value::Object(body));
    write_json(out, &doc)
}

/// `value` as indented JSON and a newline.
///
/// # Errors
///
/// When serializing or writing fails.
pub fn write_json<T: Serialize + ?Sized>(
    out: &mut dyn std::io::Write,
    value: &T,
) -> anyhow::Result<()> {
    serde_json::to_writer_pretty(&mut *out, value).context("cannot write JSON")?;
    writeln!(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_document_has_kind_message_and_details() {
        let failure = Failure::usage("confirmation_required", "type it")
            .with("confirmation", serde_json::json!({"kind": "yes"}));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        write_error(&mut out, &mut err, &failure).unwrap();
        let doc: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(
            doc,
            serde_json::json!({"error": {
                "kind": "confirmation_required",
                "message": "type it",
                "confirmation": {"kind": "yes"},
            }})
        );
        assert_eq!(String::from_utf8(err).unwrap(), "error: type it\n");
        assert_eq!(failure.status, Status::Usage);
    }

    #[test]
    fn failures_survive_anyhow_with_their_kind() {
        let err: anyhow::Error = Failure::new("git", "boom").into();
        let err = err.context("while scanning");
        assert_eq!(err.downcast_ref::<Failure>().unwrap().kind, "git");
    }
}
