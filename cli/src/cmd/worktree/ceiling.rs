//! `progenes worktree ceiling`: adds `<main checkout>/.worktrees` to
//! `ceiling_paths` in the user's `miserc.toml`.
//!
//! mise reads config from every parent directory, so a worktree under
//! `.worktrees/` also loads the main checkout's `mise.toml`, `.env.local` and
//! `node_modules/.bin` (ahead of its own on `PATH`). `ceiling_paths` stops that
//! lookup, but only from `miserc.toml` (`mise.toml` `[settings]` is read too
//! late) and only as an absolute path, hence a per-user setting.
//!
//! The file is edited with `toml_edit`: comments, ordering and the layout of
//! the array (single-line or one value per line) are kept. Running it again is
//! a no-op. The file is rewritten in place (a symlinked dotfile stays a symlink).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use clap::Args;
use serde::Serialize;
use toml_edit::{Array, DocumentMut, Item, Value};

use crate::cmd::{Context, Status};
use crate::sys::exec::CommandError;
use crate::sys::git::Git;

/// The `miserc.toml` key edited by this command.
pub const KEY: &str = "ceiling_paths";

/// Options of `worktree ceiling`.
#[derive(Debug, Default, Args)]
#[command(after_long_help = "\
Examples:
  progenes worktree ceiling                   # add the entry (no-op when present)
  progenes worktree ceiling --dry-run         # say what would change, write nothing
  progenes worktree ceiling --json            # {\"miserc\", \"entry\", \"changed\"} on stdout

miserc.toml is found in $MISE_CONFIG_DIR, else $XDG_CONFIG_HOME/mise, else ~/.config/mise.
With --json, stdout holds exactly one JSON document, errors included:
{\"error\": {\"kind\": \"...\", \"message\": \"...\"}}. Exit code 0 on success, 1 on error.")]
pub struct CeilingArgs {
    /// Print the result as JSON on stdout (messages go to stderr)
    #[arg(long)]
    pub json: bool,
    /// Say what would change without writing anything
    #[arg(long)]
    pub dry_run: bool,
}

/// JSON report: `{"miserc", "entry", "changed"}`, plus `"dry_run": true` with
/// `--dry-run` (then `changed` means "would change").
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    /// The `miserc.toml` path.
    #[serde(serialize_with = "crate::sys::serde_path::lossy")]
    pub miserc: PathBuf,
    /// The ceiling path, `<main checkout>/.worktrees`.
    #[serde(serialize_with = "crate::sys::serde_path::lossy")]
    pub entry: PathBuf,
    /// Whether the file was (or, with `--dry-run`, would be) changed.
    pub changed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
}

/// A failure, with a stable `snake_case` kind for `--json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CeilingError {
    pub kind: &'static str,
    pub message: String,
}

impl CeilingError {
    fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for CeilingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CeilingError {}

/// Where `miserc.toml` lives: `$MISE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/mise`,
/// else `$HOME/.config/mise` (empty values count as unset, like `${…:-…}`).
/// `None` when none of them is set.
pub fn miserc_path(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let set = |name: &str| var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let dir = set("MISE_CONFIG_DIR")
        .or_else(|| set("XDG_CONFIG_HOME").map(|d| d.join("mise")))
        .or_else(|| set("HOME").map(|d| d.join(".config").join("mise")))?;
    Some(dir.join("miserc.toml"))
}

/// Result of [`add_entry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// The entry is already in `ceiling_paths`.
    Present,
    /// The new file content.
    Changed(String),
}

/// Adds `entry` to the top-level `ceiling_paths` array of the TOML `text`,
/// creating the key when missing. A new value copies the layout of the last
/// one (same line or its own line, trailing comma kept).
///
/// # Errors
///
/// When `text` is not valid TOML or `ceiling_paths` is not an array.
pub fn add_entry(text: &str, entry: &str) -> Result<Edit, CeilingError> {
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e| CeilingError::new("invalid_miserc", format!("not valid TOML: {e}")))?;
    let Some(item) = doc.get_mut(KEY) else {
        let mut array = Array::new();
        array.push(entry);
        // Comments at the end of a file without tables belong to the
        // document's trailer, which would render after the new key: move them
        // above it so the key is appended at the very end, like the script.
        let has_tables = doc.iter().any(|(_, item)| !item.is_value());
        let trailing = doc.trailing().as_str().unwrap_or("").to_owned();
        doc.insert(KEY, Item::Value(Value::Array(array)));
        if !has_tables && !trailing.is_empty() {
            doc.set_trailing("");
            if let Some(mut key) = doc.key_mut(KEY) {
                key.leaf_decor_mut().set_prefix(trailing);
            }
        }
        return Ok(Edit::Changed(doc.to_string()));
    };
    let Some(array) = item.as_array_mut() else {
        return Err(CeilingError::new(
            "invalid_miserc",
            format!("{KEY} is not an array of paths"),
        ));
    };
    let present = array
        .iter()
        .filter_map(Value::as_str)
        .any(|s| Path::new(s) == Path::new(entry));
    if present {
        return Ok(Edit::Present);
    }
    push_like_last(array, entry);
    Ok(Edit::Changed(doc.to_string()))
}

/// Pushes `entry` laid out like the last value: on its own line with the same
/// indentation when the array has one value per line, else after a single
/// space. Whatever followed the last value (a comment on its line, the
/// newline before `]`) stays in place: the new value goes after the comment
/// and takes over the closing whitespace.
fn push_like_last(array: &mut Array, entry: &str) {
    let trailing_comma = array.trailing_comma();
    let trailing = raw(Some(array.trailing())).to_owned();
    let mut value = Value::from(entry);
    let Some(last) = array.iter_mut().last() else {
        array.push_formatted(value);
        return;
    };
    // Only the indentation of the last line: comments above the last value
    // stay with it.
    let Some((_, indent)) = raw(last.decor().prefix()).rsplit_once('\n') else {
        // Single line: `[ "a" ]` → `[ "a", "entry" ]`.
        let suffix = raw(last.decor().suffix()).to_owned();
        last.decor_mut().set_suffix("");
        value.decor_mut().set_prefix(" ");
        value.decor_mut().set_suffix(suffix);
        array.push_formatted(value);
        return;
    };
    let indent = format!("\n{indent}");
    // Text after the last value up to the end of its line: in the value's
    // suffix without a trailing comma, in the array's trailer with one.
    let after = if trailing_comma {
        trailing
    } else {
        raw(last.decor().suffix()).to_owned()
    };
    let (same_line, rest) = match after.split_once('\n') {
        Some((line, rest)) => (line.to_owned(), format!("\n{rest}")),
        None => (after.clone(), String::new()),
    };
    let same_line = if same_line.trim().is_empty() {
        String::new()
    } else {
        same_line
    };
    let rest = if same_line.is_empty() { after } else { rest };
    value.decor_mut().set_prefix(format!("{same_line}{indent}"));
    if trailing_comma {
        array.set_trailing(rest);
    } else {
        last.decor_mut().set_suffix("");
        value.decor_mut().set_suffix(rest);
    }
    array.push_formatted(value);
}

fn raw(text: Option<&toml_edit::RawString>) -> &str {
    text.and_then(toml_edit::RawString::as_str).unwrap_or("")
}

/// Runs `worktree ceiling` with `miserc.toml` found from the process
/// environment ([`miserc_path`]).
///
/// # Errors
///
/// Only when stdout or stderr cannot be written; command failures are
/// reported (as JSON with `--json`) and give [`Status::Failed`].
pub fn run(args: &CeilingArgs, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    let miserc = miserc_path(|name| std::env::var_os(name));
    run_at(args, ctx, miserc.as_deref())
}

/// Runs `worktree ceiling` on an explicit `miserc.toml` path (tests);
/// `None` means no config directory could be found.
///
/// # Errors
///
/// As [`run`].
pub fn run_at(
    args: &CeilingArgs,
    ctx: &mut Context<'_>,
    miserc: Option<&Path>,
) -> anyhow::Result<Status> {
    match ceiling(args, ctx, miserc) {
        Ok(report) => {
            let message = match (report.changed, report.dry_run) {
                (false, _) => format!(
                    "✓ {} already in {KEY} ({})",
                    report.entry.display(),
                    report.miserc.display()
                ),
                (true, false) => format!(
                    "✓ Added {} to {KEY} ({})",
                    report.entry.display(),
                    report.miserc.display()
                ),
                (true, true) => format!(
                    "Dry run: would add {} to {KEY} ({}); nothing was changed",
                    report.entry.display(),
                    report.miserc.display()
                ),
            };
            if args.json {
                writeln!(ctx.err, "{message}")?;
                serde_json::to_writer_pretty(&mut *ctx.out, &report)
                    .context("cannot write JSON")?;
                writeln!(ctx.out)?;
            } else {
                writeln!(ctx.out, "{message}")?;
            }
            Ok(Status::Success)
        }
        Err(err) => {
            writeln!(ctx.err, "❌ {err}")?;
            if args.json {
                let doc = serde_json::json!({
                    "error": { "kind": err.kind, "message": err.message }
                });
                serde_json::to_writer_pretty(&mut *ctx.out, &doc).context("cannot write JSON")?;
                writeln!(ctx.out)?;
            }
            Ok(Status::Failed)
        }
    }
}

fn ceiling(
    args: &CeilingArgs,
    ctx: &Context<'_>,
    miserc: Option<&Path>,
) -> Result<Report, CeilingError> {
    let entry = ceiling_dir(&Git::new(ctx.runner, &ctx.cwd))?;
    let Some(miserc) = miserc else {
        return Err(CeilingError::new(
            "config_dir_unknown",
            "cannot find the mise config directory: set MISE_CONFIG_DIR, XDG_CONFIG_HOME or HOME",
        ));
    };
    let entry_str = entry.to_str().ok_or_else(|| {
        CeilingError::new(
            "invalid_path",
            format!(
                "{} is not valid UTF-8 and cannot be written to TOML",
                entry.display()
            ),
        )
    })?;
    let text = match std::fs::read_to_string(miserc) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(io_error("cannot read", miserc, &e)),
    };
    let edit = add_entry(&text, entry_str).map_err(|e| CeilingError {
        message: format!(
            "{}: {}; add \"{entry_str}\" to {KEY} by hand",
            miserc.display(),
            e.message
        ),
        ..e
    })?;
    let changed = match edit {
        Edit::Present => false,
        Edit::Changed(new_text) => {
            if !args.dry_run {
                write(miserc, &new_text)?;
            }
            true
        }
    };
    Ok(Report {
        miserc: miserc.to_owned(),
        entry,
        changed,
        dry_run: args.dry_run,
    })
}

/// `<main checkout>/.worktrees`, from the shared `.git` directory (for a bare
/// repository, `<repo.git>/.worktrees`, like the bash script).
fn ceiling_dir(git: &Git<'_>) -> Result<PathBuf, CeilingError> {
    let common = git.common_dir().map_err(|e| {
        if e.downcast_ref::<CommandError>().is_some() {
            CeilingError::new(
                "not_a_git_repository",
                format!(
                    "{} is not in a Git repository: run worktree ceiling from the main checkout or one of its worktrees",
                    git.repo().display()
                ),
            )
        } else {
            CeilingError::new("git_failed", format!("{e:#}"))
        }
    })?;
    let root = if common.file_name().is_some_and(|n| n == ".git") {
        common
            .parent()
            .map_or_else(|| common.clone(), Path::to_owned)
    } else {
        common
    };
    Ok(root.join(".worktrees"))
}

fn write(miserc: &Path, text: &str) -> Result<(), CeilingError> {
    if let Some(dir) = miserc.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| io_error("cannot create", dir, &e))?;
    }
    std::fs::write(miserc, text).map_err(|e| io_error("cannot write", miserc, &e))
}

fn io_error(what: &str, path: &Path, err: &std::io::Error) -> CeilingError {
    CeilingError::new("io", format!("{what} {}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const E: &str = "/repo/.worktrees";

    fn changed(text: &str) -> String {
        match add_entry(text, E).unwrap() {
            Edit::Changed(t) => t,
            Edit::Present => panic!("expected a change for {text:?}"),
        }
    }

    #[test]
    fn creates_the_key_in_an_empty_file() {
        assert_eq!(changed(""), "ceiling_paths = [\"/repo/.worktrees\"]\n");
    }

    #[test]
    fn appends_the_key_after_other_settings_and_before_tables() {
        assert_eq!(
            changed("# mine\nenv = [\"dev\"]\n\n[tools]\nnode = \"24\"\n"),
            "# mine\nenv = [\"dev\"]\nceiling_paths = [\"/repo/.worktrees\"]\n\n[tools]\nnode = \"24\"\n"
        );
    }

    #[test]
    fn appends_to_single_line_arrays() {
        assert_eq!(
            changed("env = [\"dev\"]\nceiling_paths = [\"/elsewhere\"]\n"),
            "env = [\"dev\"]\nceiling_paths = [\"/elsewhere\", \"/repo/.worktrees\"]\n"
        );
        assert_eq!(
            changed("ceiling_paths = []\n"),
            "ceiling_paths = [\"/repo/.worktrees\"]\n"
        );
        assert_eq!(
            changed("ceiling_paths = [ \"/a\" ] # keep\n"),
            "ceiling_paths = [ \"/a\", \"/repo/.worktrees\" ] # keep\n"
        );
    }

    #[test]
    fn appends_to_multi_line_arrays_keeping_layout_and_comments() {
        assert_eq!(
            changed("ceiling_paths = [\n  \"/elsewhere\",\n]\n"),
            "ceiling_paths = [\n  \"/elsewhere\",\n  \"/repo/.worktrees\",\n]\n"
        );
        assert_eq!(
            changed("ceiling_paths = [\n    \"/a\", # first\n    \"/b\"\n]\n"),
            "ceiling_paths = [\n    \"/a\", # first\n    \"/b\",\n    \"/repo/.worktrees\"\n]\n"
        );
        // A comment on the last value's line stays on that line.
        assert_eq!(
            changed("ceiling_paths = [\n  \"/a\" # no comma\n]\n"),
            "ceiling_paths = [\n  \"/a\", # no comma\n  \"/repo/.worktrees\"\n]\n"
        );
        assert_eq!(
            changed("ceiling_paths = [\n  \"/a\", # comma\n  # end\n]\n"),
            "ceiling_paths = [\n  \"/a\", # comma\n  \"/repo/.worktrees\",\n  # end\n]\n"
        );
        assert_eq!(
            changed(
                "# top\nceiling_paths = [\n  # work\n  \"/a\",\n  # end\n]\nenv = [\"dev\"] # e\n"
            ),
            "# top\nceiling_paths = [\n  # work\n  \"/a\",\n  \"/repo/.worktrees\",\n  # end\n]\nenv = [\"dev\"] # e\n"
        );
    }

    #[test]
    fn is_idempotent() {
        for text in [
            "ceiling_paths = [\"/repo/.worktrees\"]\n",
            "ceiling_paths = [\n  \"/x\",\n  '/repo/.worktrees/',\n]\n",
        ] {
            assert_eq!(add_entry(text, E).unwrap(), Edit::Present, "{text}");
        }
        let once = changed("ceiling_paths = [\n  \"/x\",\n]\n");
        assert_eq!(add_entry(&once, E).unwrap(), Edit::Present);
    }

    #[test]
    fn a_commented_out_entry_does_not_count() {
        assert_eq!(
            changed("# ceiling_paths = [\"/repo/.worktrees\"]\n"),
            "# ceiling_paths = [\"/repo/.worktrees\"]\nceiling_paths = [\"/repo/.worktrees\"]\n"
        );
    }

    #[test]
    fn refuses_invalid_files() {
        for text in [
            "ceiling_paths = \"/x\"\n",
            "ceiling_paths = [\n",
            "[ceiling_paths]\n",
        ] {
            let err = add_entry(text, E).unwrap_err();
            assert_eq!(err.kind, "invalid_miserc", "{text}");
        }
    }

    #[test]
    fn resolves_the_config_directory() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        assert_eq!(
            miserc_path(env(&[
                ("MISE_CONFIG_DIR", "/m"),
                ("XDG_CONFIG_HOME", "/x"),
                ("HOME", "/h"),
            ])),
            Some("/m/miserc.toml".into())
        );
        assert_eq!(
            miserc_path(env(&[
                ("MISE_CONFIG_DIR", ""),
                ("XDG_CONFIG_HOME", "/x"),
                ("HOME", "/h")
            ])),
            Some("/x/mise/miserc.toml".into())
        );
        assert_eq!(
            miserc_path(env(&[("XDG_CONFIG_HOME", ""), ("HOME", "/h")])),
            Some("/h/.config/mise/miserc.toml".into())
        );
        assert_eq!(miserc_path(env(&[])), None);
    }

    #[test]
    fn json_report_shape() {
        let report = Report {
            miserc: "/c/miserc.toml".into(),
            entry: E.into(),
            changed: true,
            dry_run: false,
        };
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            serde_json::json!({"miserc": "/c/miserc.toml", "entry": E, "changed": true})
        );
        let dry = Report {
            dry_run: true,
            ..report
        };
        assert_eq!(serde_json::to_value(&dry).unwrap()["dry_run"], true);
    }
}
