//! Edits `KEY="value"` lines of a dotenv file in place (`db sync`).
//!
//! Every line whose text starts with `KEY=` (or `export KEY=`) is replaced,
//! like the bash `set_env`; a missing key is appended at the end. Comments,
//! blank lines, other keys and their order are kept byte for byte. The file
//! is rewritten atomically (temporary file in the same directory, then
//! rename), so a crash never leaves it half written.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use serde::Serialize;

/// Where a missing env file was created from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Created {
    /// Copied from the seed file (`.env`).
    FromSeed,
    /// Neither the file nor the seed existed: started empty.
    Empty,
}

/// What [`update_file`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Updated {
    /// The file written (symlinks resolved).
    pub path: PathBuf,
    /// `Some` when the file did not exist before.
    pub created: Option<Created>,
}

/// Whether `key` is a valid variable name: `[A-Za-z_][A-Za-z0-9_]*`.
#[must_use]
pub fn is_valid_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The right-hand side for `value`: `"value"` (bash parity) when nothing in
/// it is special inside double quotes, else `'value'` (literal for dotenv,
/// dotenv-expand and shells).
///
/// # Errors
///
/// When `value` holds a line break, or both a `'` and a character that
/// double quotes would interpret (`"`, `$`, `\`, `` ` ``): no dotenv quoting
/// keeps such a value intact.
pub fn quote(value: &str) -> anyhow::Result<String> {
    ensure!(!value.contains(['\n', '\r']), "value contains a line break");
    if !value.contains(['"', '$', '\\', '`']) {
        return Ok(format!("\"{value}\""));
    }
    ensure!(
        !value.contains('\''),
        "value contains both a single quote and one of \" $ \\ `"
    );
    Ok(format!("'{value}'"))
}

/// The key a line assigns when it starts with `KEY=` or `export KEY=`.
fn assigned_key(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("export ").unwrap_or(line);
    let (key, _) = rest.split_once('=')?;
    is_valid_key(key).then_some(key)
}

/// `content` with each `(key, value)` set: lines assigning `key` are
/// replaced (an `export ` prefix and a CRLF ending are kept), missing keys
/// are appended in the given order. Pure.
///
/// # Errors
///
/// On an invalid key or a value [`quote`] rejects.
pub fn apply(content: &str, vars: &[(&str, &str)]) -> anyhow::Result<String> {
    let mut rendered = Vec::with_capacity(vars.len());
    for (key, value) in vars {
        ensure!(is_valid_key(key), "invalid variable name {key:?}");
        let quoted = quote(value).with_context(|| format!("cannot write {key}"))?;
        rendered.push((*key, format!("{key}={quoted}")));
    }
    let mut found = vec![false; rendered.len()];
    let mut out = String::with_capacity(content.len() + 64);
    for line in content.split_inclusive('\n') {
        let (body, ending) = split_ending(line);
        let index = assigned_key(body).and_then(|k| rendered.iter().position(|(key, _)| *key == k));
        match index {
            Some(i) => {
                found[i] = true;
                if body.starts_with("export ") {
                    out.push_str("export ");
                }
                out.push_str(&rendered[i].1);
                out.push_str(if ending.is_empty() { "\n" } else { ending });
            }
            None => out.push_str(line),
        }
    }
    for ((_, line), done) in rendered.iter().zip(found) {
        if done {
            continue;
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

/// Splits `line` into its text and its line ending (`\r\n`, `\n` or none).
fn split_ending(line: &str) -> (&str, &str) {
    if let Some(body) = line.strip_suffix("\r\n") {
        (body, "\r\n")
    } else if let Some(body) = line.strip_suffix('\n') {
        (body, "\n")
    } else {
        (line, "")
    }
}

/// Sets `vars` in the file at `path`, creating it from `seed` (`.env`) or
/// empty when it does not exist. The new content is written to a temporary
/// file next to the target (permissions copied from the original or the
/// seed) and renamed over it. A symlink is followed: its target is updated.
///
/// # Errors
///
/// When a file cannot be read or written, or [`apply`] fails (nothing is
/// written then).
pub fn update_file(path: &Path, seed: &Path, vars: &[(&str, &str)]) -> anyhow::Result<Updated> {
    let (target, original, created, perms_from) = if path.exists() {
        let target =
            fs::canonicalize(path).with_context(|| format!("cannot resolve {}", path.display()))?;
        let text = read(&target)?;
        (target.clone(), text, None, Some(target))
    } else if seed.is_file() {
        (
            path.to_path_buf(),
            read(seed)?,
            Some(Created::FromSeed),
            Some(seed.to_path_buf()),
        )
    } else {
        (
            path.to_path_buf(),
            String::new(),
            Some(Created::Empty),
            None,
        )
    };
    let content = apply(&original, vars)?;
    write_atomic(&target, content.as_bytes(), perms_from.as_deref())?;
    Ok(Updated {
        path: target,
        created,
    })
}

fn read(path: &Path) -> anyhow::Result<String> {
    let bytes = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    match String::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(_) => bail!("{} is not valid UTF-8", path.display()),
    }
}

/// Writes `bytes` to a temporary file in `path`'s directory, then renames it
/// over `path`.
fn write_atomic(path: &Path, bytes: &[u8], perms_from: Option<&Path>) -> anyhow::Result<()> {
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let mut tmp = tempfile::Builder::new()
        .prefix(".progenes-env-")
        .tempfile_in(dir)
        .with_context(|| format!("cannot create a temporary file in {}", dir.display()))?;
    tmp.write_all(bytes)
        .and_then(|()| tmp.as_file().sync_all())
        .with_context(|| format!("cannot write {}", tmp.path().display()))?;
    if let Some(source) = perms_from {
        let perms = fs::metadata(source)
            .with_context(|| format!("cannot read {}", source.display()))?
            .permissions();
        fs::set_permissions(tmp.path(), perms)
            .with_context(|| format!("cannot set permissions on {}", tmp.path().display()))?;
    }
    tmp.persist(path)
        .map_err(|e| e.error)
        .with_context(|| format!("cannot replace {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(content: &str, vars: &[(&str, &str)]) -> String {
        apply(content, vars).unwrap()
    }

    #[test]
    fn replaces_a_present_key_in_place() {
        let before = "# db\nA=1\nDATABASE_URL=\"old\"\nB=2\n";
        assert_eq!(
            set(before, &[("DATABASE_URL", "new")]),
            "# db\nA=1\nDATABASE_URL=\"new\"\nB=2\n"
        );
    }

    #[test]
    fn appends_a_missing_key_in_the_given_order() {
        assert_eq!(
            set("A=1\n", &[("Y", "y"), ("X", "x")]),
            "A=1\nY=\"y\"\nX=\"x\"\n"
        );
        // Missing final newline: one is added before appending.
        assert_eq!(set("A=1", &[("X", "x")]), "A=1\nX=\"x\"\n");
        assert_eq!(set("", &[("X", "x")]), "X=\"x\"\n");
    }

    #[test]
    fn leaves_commented_and_similar_keys_alone() {
        let before = "# DATABASE_URL=\"commented\"\n#DATABASE_URL=x\n DATABASE_URL=indented\nDATABASE_URL_OLD=1\n";
        assert_eq!(
            set(before, &[("DATABASE_URL", "v")]),
            format!("{before}DATABASE_URL=\"v\"\n")
        );
    }

    #[test]
    fn replaces_every_duplicate_and_keeps_export_and_crlf() {
        let before = "K=1\r\nexport K=2\nK=3";
        assert_eq!(
            set(before, &[("K", "v")]),
            "K=\"v\"\r\nexport K=\"v\"\nK=\"v\"\n"
        );
    }

    #[test]
    fn quotes_values_with_double_quotes_and_dollars_literally() {
        assert_eq!(quote("plain").unwrap(), "\"plain\"");
        assert_eq!(quote("pa\"ss").unwrap(), "'pa\"ss'");
        assert_eq!(quote("p$HOME").unwrap(), "'p$HOME'");
        assert_eq!(quote("a\\b`c").unwrap(), "'a\\b`c'");
        assert_eq!(quote("it's").unwrap(), "\"it's\"");
        assert!(quote("it's $x").is_err());
        assert!(quote("a\nb").is_err());
        assert_eq!(set("P=old\n", &[("P", "x\"y$z")]), "P='x\"y$z'\n");
    }

    #[test]
    fn rejects_invalid_keys_and_values_without_partial_output() {
        assert!(apply("", &[("1X", "v")]).is_err());
        assert!(apply("", &[("A-B", "v")]).is_err());
        let err = apply("", &[("OK", "v"), ("BAD", "'$")]).unwrap_err();
        assert!(format!("{err:#}").contains("cannot write BAD"));
        assert!(is_valid_key("_A1"));
        assert!(!is_valid_key(""));
    }

    #[test]
    fn update_file_edits_an_existing_file_atomically_and_keeps_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env.local");
        fs::write(&path, "# keep\nA=1\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let done = update_file(&path, &dir.path().join(".env"), &[("A", "2"), ("B", "3")]).unwrap();
        assert_eq!(done.created, None);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# keep\nA=\"2\"\nB=\"3\"\n"
        );
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
        // No temporary file left behind.
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from(".env.local")]);
    }

    #[test]
    fn update_file_creates_from_the_seed_or_empty() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join(".env");
        let path = dir.path().join(".env.local");
        let done = update_file(&path, &seed, &[("A", "1")]).unwrap();
        assert_eq!(done.created, Some(Created::Empty));
        assert_eq!(fs::read_to_string(&path).unwrap(), "A=\"1\"\n");

        fs::remove_file(&path).unwrap();
        fs::write(&seed, "# from .env\nA=0\nOTHER=x\n").unwrap();
        let done = update_file(&path, &seed, &[("A", "1")]).unwrap();
        assert_eq!(done.created, Some(Created::FromSeed));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# from .env\nA=\"1\"\nOTHER=x\n"
        );
        // The seed is untouched.
        assert_eq!(
            fs::read_to_string(&seed).unwrap(),
            "# from .env\nA=0\nOTHER=x\n"
        );
    }

    #[test]
    fn update_file_follows_a_symlink_and_writes_nothing_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.env");
        let link = dir.path().join(".env.local");
        fs::write(&real, "A=1\n").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        update_file(&link, Path::new("/nonexistent"), &[("A", "2")]).unwrap();
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&real).unwrap(), "A=\"2\"\n");

        assert!(update_file(&link, Path::new("/nonexistent"), &[("A", "'\"")]).is_err());
        assert_eq!(fs::read_to_string(&real).unwrap(), "A=\"2\"\n");
    }
}
