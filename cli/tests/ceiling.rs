//! `worktree ceiling` against real temporary repositories: parity with
//! the former `tests/worktree-ceiling.sh`, multi-line arrays, idempotence, `--dry-run`
//! and `--json`. In-process runs pass the `miserc.toml` path explicitly
//! (`run_at`); the config directory lookup is checked on the real binary,
//! with its environment set per child process (never `set_var`).

mod common;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::TestRepo;
use progenes_cli::cmd::interactive::NoUi;
use progenes_cli::cmd::worktree::ceiling::{CeilingArgs, run_at};
use progenes_cli::config::Config;
use progenes_cli::{Context, Status};

/// A repository with a linked worktree at `repo/.worktrees/feature` and a
/// config directory `<tmp>/config` (not created).
struct Fixture {
    t: TestRepo,
    feature: PathBuf,
    miserc: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let t = TestRepo::new();
        let feature = t.repo.join(".worktrees/feature");
        t.git([
            OsStr::new("worktree"),
            OsStr::new("add"),
            OsStr::new("--quiet"),
            OsStr::new("-b"),
            OsStr::new("feature"),
            feature.as_os_str(),
        ]);
        let miserc = t.root.join("config/miserc.toml");
        Self { t, feature, miserc }
    }

    fn ceiling(&self) -> String {
        format!("{}/.worktrees", self.t.repo.display())
    }

    /// Where Claude Code creates its worktrees.
    fn claude(&self) -> String {
        format!("{}/.claude/worktrees", self.t.repo.display())
    }

    /// Both entries as TOML strings, comma-separated.
    fn both(&self) -> String {
        format!("\"{}\", \"{}\"", self.ceiling(), self.claude())
    }

    fn read(&self) -> String {
        std::fs::read_to_string(&self.miserc).unwrap()
    }

    fn write(&self, text: &str) {
        std::fs::create_dir_all(self.miserc.parent().unwrap()).unwrap();
        std::fs::write(&self.miserc, text).unwrap();
    }

    /// Runs in `cwd`; returns (status, stdout, stderr). An error returned
    /// without `--json` is printed on stderr with status `Failed`, like `main`.
    fn run(&self, cwd: &Path, json: bool, dry_run: bool) -> (Status, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let status = {
            let mut ctx = Context {
                runner: &self.t.runner,
                cwd: cwd.to_path_buf(),
                config: Config::default(),
                out: &mut out,
                err: &mut err,
                ui: &mut NoUi,
            };
            run_at(&CeilingArgs { json, dry_run }, &mut ctx, Some(&self.miserc))
        };
        let status = status.unwrap_or_else(|e| {
            err.extend_from_slice(format!("error: {e:#}\n").as_bytes());
            Status::Failed
        });
        (
            status,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }
}

#[test]
fn creates_miserc_and_is_idempotent_across_checkouts() {
    let f = Fixture::new();
    let (status, out, _) = f.run(&f.feature, false, false);
    assert_eq!(status, Status::Success);
    assert_eq!(f.read(), format!("ceiling_paths = [{}]\n", f.both()));
    assert_eq!(
        out,
        format!(
            "✓ Added {} to ceiling_paths ({m})\n✓ Added {} to ceiling_paths ({m})\n",
            f.ceiling(),
            f.claude(),
            m = f.miserc.display()
        )
    );

    let (status, out, _) = f.run(&f.t.repo, false, false);
    assert_eq!(status, Status::Success);
    assert_eq!(f.read(), format!("ceiling_paths = [{}]\n", f.both()));
    assert_eq!(out.matches("already in ceiling_paths").count(), 2, "{out}");
}

#[test]
fn each_entry_is_added_only_when_missing() {
    let f = Fixture::new();
    // A miserc written by v3.0.0 holds only .worktrees.
    f.write(&format!("ceiling_paths = [\"{}\"]\n", f.ceiling()));
    let (status, out, _) = f.run(&f.t.repo, true, false);
    assert_eq!(status, Status::Success);
    assert_eq!(f.read(), format!("ceiling_paths = [{}]\n", f.both()));
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        json["entries"],
        serde_json::json!([
            {"entry": f.ceiling(), "changed": false},
            {"entry": f.claude(), "changed": true},
        ])
    );
    assert_eq!(json["changed"], true);
}

#[test]
fn appends_to_single_line_arrays() {
    let f = Fixture::new();
    f.write("env = [\"dev\"]\nceiling_paths = [\"/elsewhere\"]\n");
    f.run(&f.t.repo, false, false);
    assert_eq!(
        f.read(),
        format!(
            "env = [\"dev\"]\nceiling_paths = [\"/elsewhere\", {}]\n",
            f.both()
        )
    );

    f.write("ceiling_paths = []\n");
    f.run(&f.t.repo, false, false);
    assert_eq!(f.read(), format!("ceiling_paths = [{}]\n", f.both()));
}

#[test]
fn appends_to_multi_line_arrays_keeping_comments() {
    let f = Fixture::new();
    f.write("# user settings\nceiling_paths = [\n  \"/elsewhere\", # other repo\n]\n");
    let (status, _, _) = f.run(&f.t.repo, false, false);
    assert_eq!(status, Status::Success);
    let expected = format!(
        "# user settings\nceiling_paths = [\n  \"/elsewhere\", # other repo\n  \"{}\",\n  \"{}\",\n]\n",
        f.ceiling(),
        f.claude()
    );
    assert_eq!(f.read(), expected);

    let (_, out, _) = f.run(&f.feature, false, false);
    assert!(out.contains("already in ceiling_paths"), "{out}");
    assert_eq!(f.read(), expected, "a second run changes nothing");
}

#[test]
fn dry_run_writes_nothing() {
    let f = Fixture::new();
    let (status, out, _) = f.run(&f.t.repo, false, true);
    assert_eq!(status, Status::Success);
    assert!(out.starts_with("Dry run: would add "), "{out}");
    assert_eq!(out.lines().count(), 2, "{out}");
    assert!(
        !f.miserc.parent().unwrap().exists(),
        "no directory is created"
    );

    f.write("ceiling_paths = [\"/elsewhere\"]\n");
    let (_, json, _) = f.run(&f.t.repo, true, true);
    assert_eq!(f.read(), "ceiling_paths = [\"/elsewhere\"]\n");
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["changed"], true);
    assert_eq!(json["dry_run"], true);
}

#[test]
fn json_reports_changes_on_stdout_and_messages_on_stderr() {
    let f = Fixture::new();
    let (status, out, err) = f.run(&f.feature, true, false);
    assert_eq!(status, Status::Success);
    let expected = serde_json::json!({
        "miserc": f.miserc.to_str().unwrap(),
        "entries": [
            {"entry": f.ceiling(), "changed": true},
            {"entry": f.claude(), "changed": true},
        ],
        "changed": true,
    });
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        expected
    );
    assert!(err.contains("Added"), "{err}");

    let (_, out, _) = f.run(&f.t.repo, true, false);
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["changed"], false);
    assert_eq!(json["entries"][1]["changed"], false);
}

#[test]
fn invalid_toml_is_refused_without_editing() {
    let f = Fixture::new();
    f.write("ceiling_paths = \"/elsewhere\"\n");
    let (status, out, err) = f.run(&f.t.repo, true, false);
    assert_eq!(status, Status::Failed);
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["error"]["kind"], "invalid_miserc");
    assert!(err.contains("by hand"), "{err}");
    assert_eq!(f.read(), "ceiling_paths = \"/elsewhere\"\n");
}

#[test]
fn outside_a_repository_is_an_error() {
    let f = Fixture::new();
    let (status, out, err) = f.run(&f.t.root, false, false);
    assert_eq!(status, Status::Failed);
    assert_eq!(out, "");
    assert!(err.contains("not in a Git repository"), "{err}");

    let (status, out, _) = f.run(&f.t.root, true, false);
    assert_eq!(status, Status::Failed);
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["error"]["kind"], "not_a_git_repository");
    assert!(!f.miserc.exists());
}

/// The real binary in `cwd` with only the given variables (plus `PATH` and
/// the git isolation of [`common::IsolatedRunner`]).
fn binary(cwd: &Path, vars: &[(&str, &Path)], args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_progenes"));
    cmd.args(["worktree", "ceiling"])
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    for (key, value) in vars {
        cmd.env(key, value);
    }
    cmd.output().unwrap()
}

#[test]
fn binary_finds_the_config_directory_from_the_environment() {
    let f = Fixture::new();
    let root = &f.t.root;
    let cases = [
        (
            vec![
                ("MISE_CONFIG_DIR", root.join("m")),
                ("XDG_CONFIG_HOME", root.join("x")),
                ("HOME", root.join("h")),
            ],
            root.join("m/miserc.toml"),
        ),
        (
            vec![
                ("XDG_CONFIG_HOME", root.join("x")),
                ("HOME", root.join("h")),
            ],
            root.join("x/mise/miserc.toml"),
        ),
        (
            vec![("HOME", root.join("h"))],
            root.join("h/.config/mise/miserc.toml"),
        ),
    ];
    for (vars, expected) in cases {
        let vars: Vec<(&str, &Path)> = vars.iter().map(|(k, v)| (*k, v.as_path())).collect();
        let out = binary(&f.feature, &vars, &["--json"]);
        assert!(out.status.success(), "{vars:?}: {out:?}");
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(json["miserc"], expected.to_str().unwrap(), "{vars:?}");
        assert_eq!(json["changed"], true);
        assert!(expected.is_file(), "{}", expected.display());
    }
}

#[test]
fn binary_json_error_is_one_document_with_exit_code_1() {
    let f = Fixture::new();
    let out = binary(&f.t.root, &[("HOME", &f.t.root)], &["--json"]);
    assert_eq!(out.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["error"]["kind"], "not_a_git_repository");
    assert!(String::from_utf8_lossy(&out.stderr).contains("not in a Git repository"));

    let out = binary(&f.feature, &[], &["--json"]);
    assert_eq!(out.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["error"]["kind"], "config_dir_unknown");
}
