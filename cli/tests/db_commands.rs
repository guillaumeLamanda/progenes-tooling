//! `db sync/status/list/delete/reset` flows with every external program
//! (`git`, `neon`, `vc`) scripted on a `FakeRunner`; the env file lives in a
//! temporary directory used as the working directory.

use std::fs;
use std::path::{Path, PathBuf};

use clap::Parser as _;
use progenes_cli::cmd::interactive::NoUi;
use progenes_cli::config::Config;
use progenes_cli::sys::exec::{FakeRunner, Output};
use progenes_cli::{Cli, Context, Status};
use serde_json::Value;
use tempfile::TempDir;

const DIRECT: &str =
    "postgresql://owner:npg_s3cret@ep-x-123.eu.aws.neon.tech/neondb?sslmode=require";
const POOLED: &str =
    "postgresql://owner:npg_s3cret@ep-x-123-pooler.eu.aws.neon.tech/neondb?sslmode=require";
const SECRET: &str = "npg_s3cret";
const NONE: [String; 0] = [];
const GH_REPO_VIEW: [&str; 5] = [
    "gh",
    "repo",
    "view",
    "--json",
    "nameWithOwner,defaultBranchRef",
];

const LIST: [&str; 7] = [
    "neon",
    "branches",
    "list",
    "--project-id",
    "proj",
    "--output",
    "json",
];

struct Env {
    tmp: TempDir,
    fake: FakeRunner,
    config: Config,
}

struct Run {
    status: anyhow::Result<Status>,
    out: String,
    err: String,
}

impl Run {
    fn ok(&self) -> Status {
        match &self.status {
            Ok(s) => *s,
            Err(e) => panic!("error: {e:#}\nstderr: {}", self.err),
        }
    }

    /// stdout must be exactly one JSON document.
    fn json(&self) -> Value {
        serde_json::from_str(&self.out)
            .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}):\n{}", self.out))
    }

    fn error_kind(&self) -> String {
        assert_eq!(self.ok(), Status::Failed);
        let doc = self.json();
        assert!(doc["error"]["message"].is_string(), "{doc}");
        doc["error"]["kind"].as_str().unwrap().to_owned()
    }

    fn assert_no_secret(&self) {
        assert!(!self.out.contains(SECRET), "stdout leaks the password");
        assert!(!self.err.contains(SECRET), "stderr leaks the password");
    }
}

impl Env {
    /// On git branch `branch` (`None` = detached), `origin/HEAD` unset.
    fn new(branch: Option<&str>) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let env = Self {
            tmp,
            fake: FakeRunner::new(),
            config: Config::from_vars([("NEON_PROJECT_ID", "proj")]),
        };
        env.fake.on(
            env.git(&["branch", "--show-current"]),
            Output::ok(branch.map_or_else(String::new, |b| format!("{b}\n"))),
        );
        env
    }

    fn cwd(&self) -> &Path {
        self.tmp.path()
    }

    fn git(&self, args: &[&str]) -> Vec<String> {
        let mut cmd = vec![
            "git".to_owned(),
            "-C".to_owned(),
            self.cwd().to_string_lossy().into_owned(),
        ];
        cmd.extend(args.iter().map(|a| (*a).to_owned()));
        cmd
    }

    fn origin_head(&self, default: Option<&str>) {
        let argv = self.git(&[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ]);
        match default {
            Some(d) => self.fake.on(argv, Output::ok(format!("origin/{d}\n"))),
            None => self.fake.on(argv, Output::failure(1, "")),
        };
    }

    /// `gh repo view` answers `default` as the GitHub default branch
    /// (`None`: an empty repository, `defaultBranchRef: null`).
    fn github(&self, default: Option<&str>) {
        let r#ref = default.map_or("null".to_owned(), |d| format!(r#"{{"name":"{d}"}}"#));
        self.fake.on(
            GH_REPO_VIEW,
            Output::ok(format!(
                r#"{{"nameWithOwner":"o/r","defaultBranchRef":{ref}}}"#
            )),
        );
    }

    /// Calls to `gh` or reading `origin/HEAD`: the default branch lookup.
    fn default_branch_calls(&self) -> Vec<String> {
        self.fake
            .call_lines()
            .into_iter()
            .filter(|l| l.starts_with("gh ") || l.contains("refs/remotes/origin/HEAD"))
            .collect()
    }

    fn neon_list(&self, branches: &Value) {
        self.fake.on(LIST, Output::ok(branches.to_string()));
    }

    fn connection_strings(&self, name: &str) {
        self.fake.on(
            [
                "neon",
                "connection-string",
                name,
                "--project-id",
                "proj",
                "--pooled",
            ],
            Output::ok(format!("{POOLED}\n")),
        );
        self.fake.on(
            ["neon", "connection-string", name, "--project-id", "proj"],
            Output::ok(format!("{DIRECT}\n")),
        );
    }

    fn create(&self, name: &str, output: Output) {
        self.fake.on(
            [
                "neon",
                "branches",
                "create",
                "--project-id",
                "proj",
                "--name",
                name,
                "--parent",
                "main",
                "--output",
                "json",
            ],
            output,
        );
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.cwd().join(rel)
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).unwrap()
    }

    fn run(&self, argv: &[&str]) -> Run {
        let cli = Cli::try_parse_from(argv).unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let status = {
            let mut ctx = Context {
                runner: &self.fake,
                cwd: self.cwd().to_path_buf(),
                config: self.config.clone(),
                out: &mut out,
                err: &mut err,
                ui: &mut NoUi,
            };
            progenes_cli::run_with(&cli, &mut ctx)
        };
        Run {
            status,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
        }
    }

    fn neon_calls(&self) -> Vec<String> {
        self.fake
            .call_lines()
            .into_iter()
            .filter(|l| l.starts_with("neon "))
            .collect()
    }

    /// Calls that change something.
    fn mutations(&self) -> Vec<String> {
        self.fake
            .call_lines()
            .into_iter()
            .filter(|l| {
                l.starts_with("neon branches create")
                    || l.starts_with("neon branches delete")
                    || l.starts_with("vc ")
            })
            .collect()
    }
}

fn branch(id: &str, name: &str) -> Value {
    serde_json::json!({
        "id": id, "name": name, "parent_id": "br-main", "current_state": "ready",
        "created_at": "2026-12-01T10:00:00Z", "updated_at": "2026-12-10T10:00:00Z"
    })
}

fn main_branch() -> Value {
    serde_json::json!({"id": "br-main", "name": "main", "default": true, "current_state": "ready",
        "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-12-14T00:00:00Z"})
}

fn created(id: &str, name: &str) -> Output {
    Output::ok(serde_json::json!({ "branch": branch(id, name), "endpoints": [] }).to_string())
}

// ---------------------------------------------------------------- sync

#[test]
fn sync_creates_the_branch_and_writes_the_12_keys_from_dot_env() {
    let env = Env::new(Some("feat/login page"));
    env.neon_list(&serde_json::json!([main_branch()]));
    env.create(
        "preview/feat/login-page",
        created("br-new", "preview/feat/login-page"),
    );
    env.connection_strings("preview/feat/login-page");
    fs::write(
        env.path(".env"),
        "# shared settings\nAPP_NAME=\"x\"\nDATABASE_URL=\"placeholder\"\n",
    )
    .unwrap();

    let run = env.run(&["progenes", "db", "sync"]);
    assert_eq!(run.ok(), Status::Success);
    run.assert_no_secret();
    let content = env.read(".env.local");
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines[0], "# shared settings");
    assert_eq!(lines[1], "APP_NAME=\"x\"");
    assert_eq!(lines[2], format!("DATABASE_URL=\"{POOLED}\""));
    assert_eq!(lines.len(), 3 + 11);
    for expected in [
        format!("DIRECT_DATABASE_URL=\"{DIRECT}\""),
        format!("POSTGRES_URL_NON_POOLING=\"{DIRECT}\""),
        "POSTGRES_USER=\"owner\"".to_owned(),
        format!("POSTGRES_PASSWORD=\"{SECRET}\""),
        "POSTGRES_HOST=\"ep-x-123-pooler.eu.aws.neon.tech\"".to_owned(),
        "POSTGRES_PGHOST_UNPOOLED=\"ep-x-123.eu.aws.neon.tech\"".to_owned(),
        "POSTGRES_DATABASE=\"neondb\"".to_owned(),
    ] {
        assert!(lines.contains(&expected.as_str()), "{expected}\n{content}");
    }
    // .env is untouched.
    assert!(env.read(".env").contains("placeholder"));
    assert!(
        run.out
            .contains("✓ .env.local updated with Neon branch credentials")
    );
    assert!(run.out.contains("Branch: preview/feat/login-page"));
    assert!(run.err.contains("creating it from .env"), "{}", run.err);
    assert_eq!(
        env.mutations(),
        [
            "neon branches create --project-id proj --name preview/feat/login-page --parent main --output json"
        ]
    );
    env.fake.assert_no_unexpected();
}

#[test]
fn sync_reuses_an_existing_branch_and_edits_the_env_file_in_place() {
    let env = Env::new(Some("feat/x"));
    env.neon_list(&serde_json::json!([
        main_branch(),
        branch("br-x", "preview/feat/x")
    ]));
    env.connection_strings("preview/feat/x");
    fs::write(
        env.path(".env.local"),
        "# mine\nPOSTGRES_USER=\"old\"\nKEEP=1\n",
    )
    .unwrap();

    let run = env.run(&["progenes", "db", "sync", "--json"]);
    assert_eq!(run.ok(), Status::Success);
    run.assert_no_secret();
    let doc = run.json();
    assert_eq!(doc["dry_run"], false);
    assert_eq!(doc["git_branch"], "feat/x");
    assert_eq!(doc["source"], "neon");
    assert_eq!(doc["neon_branch"]["name"], "preview/feat/x");
    assert_eq!(doc["neon_branch"]["id"], "br-x");
    assert_eq!(doc["neon_branch"]["action"], "reuse");
    assert_eq!(doc["env_file"], ".env.local");
    assert_eq!(doc["env_file_created"], Value::Null);
    assert_eq!(doc["keys"].as_array().unwrap().len(), 12);
    assert_eq!(doc["connection"]["database"], "neondb");
    assert_eq!(
        doc["connection"]["pooled_host"],
        "ep-x-123-pooler.eu.aws.neon.tech"
    );

    let content = env.read(".env.local");
    assert!(
        content.starts_with("# mine\nPOSTGRES_USER=\"owner\"\nKEEP=1\n"),
        "{content}"
    );
    assert_eq!(env.mutations(), NONE);
    env.fake.assert_no_unexpected();
}

#[test]
fn sync_on_main_pulls_from_vercel() {
    let env = Env::new(Some("main"));
    env.fake
        .on(["vc", "env", "pull", ".env.local", "--yes"], Output::ok(""));
    let run = env.run(&["progenes", "db", "sync"]);
    assert_eq!(run.ok(), Status::Success);
    assert_eq!(run.out, "✓ .env.local updated from Vercel\n");
    assert_eq!(env.neon_calls(), NONE);
    assert_eq!(
        env.fake.calls().last().unwrap().get_current_dir(),
        Some(env.cwd())
    );
    env.fake.assert_no_unexpected();
}

#[test]
fn sync_on_a_default_branch_other_than_main_uses_a_neon_branch() {
    // Created when missing.
    let env = Env::new(Some("develop"));
    env.neon_list(&serde_json::json!([main_branch()]));
    env.create("preview/develop", created("br-dev", "preview/develop"));
    env.connection_strings("preview/develop");
    let doc = env.run(&["progenes", "db", "sync", "--json"]).json();
    assert_eq!(doc["source"], "neon");
    assert_eq!(doc["neon_branch"]["name"], "preview/develop");
    assert_eq!(doc["neon_branch"]["action"], "create");
    assert!(
        env.read(".env.local")
            .contains(&format!("DATABASE_URL=\"{POOLED}\""))
    );
    assert_eq!(
        env.mutations(),
        [
            "neon branches create --project-id proj --name preview/develop --parent main --output json"
        ]
    );
    env.fake.assert_no_unexpected();

    // Reused when present.
    let env = Env::new(Some("develop"));
    env.neon_list(&serde_json::json!([
        main_branch(),
        branch("br-dev", "preview/develop")
    ]));
    env.connection_strings("preview/develop");
    let doc = env.run(&["progenes", "db", "sync", "--json"]).json();
    assert_eq!(doc["source"], "neon");
    assert_eq!(doc["neon_branch"]["action"], "reuse");
    assert_eq!(env.mutations(), NONE);
    env.fake.assert_no_unexpected();
}

#[test]
fn sync_vercel_failure_hints_login() {
    let env = Env::new(Some("main"));
    env.fake
        .on_prefix(["vc"], Output::failure(1, "Error: not linked"));
    let run = env.run(&["progenes", "db", "sync", "--json"]);
    assert_eq!(run.error_kind(), "vercel");
    assert!(
        run.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("vc login")
    );
}

#[test]
fn sync_dry_run_changes_nothing() {
    let env = Env::new(Some("feat/x"));
    env.neon_list(&serde_json::json!([main_branch()]));
    fs::write(env.path(".env"), "A=1\n").unwrap();

    let run = env.run(&["progenes", "db", "sync", "--dry-run", "--json"]);
    assert_eq!(run.ok(), Status::Success);
    let doc = run.json();
    assert_eq!(doc["dry_run"], true);
    assert_eq!(doc["neon_branch"]["action"], "create");
    assert_eq!(doc["neon_branch"]["id"], Value::Null);
    assert_eq!(doc["neon_branch"]["parent"], "main");
    assert_eq!(doc["env_file_created"], "from_seed");
    assert_eq!(doc["connection"], Value::Null);
    assert!(!env.path(".env.local").exists());
    assert_eq!(env.mutations(), NONE);
    // No connection string fetched in a dry run.
    assert_eq!(env.neon_calls(), [LIST.join(" ")]);

    let text = env.run(&["progenes", "db", "sync", "--dry-run"]);
    assert!(text.out.starts_with("Dry run: nothing was changed.\nWould create Neon branch preview/feat/x from main\nWould create .env.local from .env\n"), "{}", text.out);
    env.fake.assert_no_unexpected();
    // sync never looks up the default branch: no gh call, works without gh.
    assert_eq!(env.default_branch_calls(), NONE);
}

#[test]
fn sync_dry_run_on_main_does_not_call_vercel() {
    let env = Env::new(Some("main"));
    let run = env.run(&["progenes", "db", "sync", "--dry-run"]);
    assert_eq!(run.ok(), Status::Success);
    assert!(run.out.contains("Would run: vc env pull .env.local --yes"));
    assert_eq!(env.mutations(), NONE);
    env.fake.assert_no_unexpected();
}

#[test]
fn sync_errors_are_one_json_document_with_a_kind() {
    // No project.
    let mut env = Env::new(Some("feat/x"));
    env.config = Config::default();
    let run = env.run(&["progenes", "db", "sync", "--json"]);
    assert_eq!(run.error_kind(), "config");
    assert!(run.err.contains("NEON_PROJECT_ID not set in mise.toml"));
    // Without --json the error goes back to main (stderr, code 1).
    let run = env.run(&["progenes", "db", "sync"]);
    assert_eq!(
        run.status.unwrap_err().to_string(),
        "NEON_PROJECT_ID not set in mise.toml"
    );
    assert_eq!(run.out, "");

    // Detached HEAD.
    let env = Env::new(None);
    assert_eq!(
        env.run(&["progenes", "db", "sync", "--json"]).error_kind(),
        "detached_head"
    );

    // Neon down.
    let env = Env::new(Some("feat/x"));
    env.fake.on(LIST, Output::failure(1, "neon: unauthorized"));
    let run = env.run(&["progenes", "db", "sync", "--json"]);
    assert_eq!(run.error_kind(), "neon");
    assert!(
        run.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unauthorized")
    );
}

#[test]
fn sync_rejects_an_unparsable_connection_string_without_touching_the_file() {
    let env = Env::new(Some("feat/x"));
    env.neon_list(&serde_json::json!([branch("br-x", "preview/feat/x")]));
    env.fake.on(
        [
            "neon",
            "connection-string",
            "preview/feat/x",
            "--project-id",
            "proj",
            "--pooled",
        ],
        Output::ok(POOLED),
    );
    env.fake.on(
        [
            "neon",
            "connection-string",
            "preview/feat/x",
            "--project-id",
            "proj",
        ],
        Output::ok("mysql://owner:npg_s3cret@host/db"),
    );
    fs::write(env.path(".env.local"), "A=1\n").unwrap();
    let run = env.run(&["progenes", "db", "sync", "--json"]);
    assert_eq!(run.error_kind(), "connection_string");
    run.assert_no_secret();
    assert_eq!(env.read(".env.local"), "A=1\n");
}

// ---------------------------------------------------------------- status

#[test]
fn status_reports_exists_missing_and_production() {
    let env = Env::new(Some("feat/x"));
    env.neon_list(&serde_json::json!([
        main_branch(),
        branch("br-x", "preview/feat/x")
    ]));
    let run = env.run(&["progenes", "db", "status"]);
    assert_eq!(
        run.out,
        "Git branch: feat/x\nNeon branch: preview/feat/x\nStatus: exists (br-x, ready)\n"
    );
    let doc = env.run(&["progenes", "db", "status", "--json"]).json();
    assert_eq!(doc["exists"], true);
    assert_eq!(doc["production"], false);
    assert_eq!(doc["source"], "neon");
    assert_eq!(doc["branch"]["id"], "br-x");

    let env = Env::new(Some("feat/y"));
    env.neon_list(&serde_json::json!([main_branch()]));
    let run = env.run(&["progenes", "db", "status"]);
    assert!(
        run.out.ends_with("Status: not created yet\n"),
        "{}",
        run.out
    );
    let doc = env.run(&["progenes", "db", "status", "--json"]).json();
    assert_eq!(doc["exists"], false);
    assert_eq!(doc["branch"], Value::Null);

    let env = Env::new(Some("main"));
    let run = env.run(&["progenes", "db", "status"]);
    assert_eq!(
        run.out,
        "Git branch: main\nDatabase: Vercel production (from vc env)\n"
    );
    let doc = env.run(&["progenes", "db", "status", "--json"]).json();
    assert_eq!(doc["production"], true);
    assert_eq!(doc["source"], "vercel");
    assert_eq!(doc["exists"], Value::Null);
    assert_eq!(env.neon_calls(), NONE);
    env.fake.assert_no_unexpected();

    // A default branch other than main has a Neon branch.
    let env = Env::new(Some("develop"));
    env.neon_list(&serde_json::json!([
        main_branch(),
        branch("br-dev", "preview/develop")
    ]));
    let run = env.run(&["progenes", "db", "status"]);
    assert_eq!(
        run.out,
        "Git branch: develop\nNeon branch: preview/develop\nStatus: exists (br-dev, ready)\n"
    );
    let doc = env.run(&["progenes", "db", "status", "--json"]).json();
    assert_eq!(doc["production"], false);
    assert_eq!(doc["source"], "neon");
    assert_eq!(doc["neon_branch"], "preview/develop");
    assert_eq!(env.mutations(), NONE);
    assert_eq!(env.default_branch_calls(), NONE);
    env.fake.assert_no_unexpected();
}

// ---------------------------------------------------------------- list

#[test]
fn list_prints_a_table_and_json() {
    let env = Env::new(Some("feat/x"));
    let mut protected = branch("br-st", "staging");
    protected["protected"] = true.into();
    env.neon_list(&serde_json::json!([
        branch("br-z", "preview/zeta"),
        protected,
        main_branch()
    ]));
    let run = env.run(&["progenes", "db", "list"]);
    assert_eq!(run.ok(), Status::Success);
    assert_eq!(
        run.out,
        "\
BRANCH        ID       STATE  FLAGS      PARENT  CREATED     UPDATED
main          br-main  ready  default    -       2026-01-01  2026-12-14
preview/zeta  br-z     ready  -          main    2026-12-01  2026-12-10
staging       br-st    ready  protected  main    2026-12-01  2026-12-10
"
    );
    let doc = env.run(&["progenes", "db", "list", "--json"]).json();
    assert_eq!(doc["project_id"], "proj");
    let names: Vec<_> = doc["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["main", "preview/zeta", "staging"]);
    // No git call: list does not depend on the current branch.
    assert!(env.fake.call_lines().iter().all(|l| l.starts_with("neon ")));

    let env = Env::new(None);
    env.neon_list(&serde_json::json!([]));
    assert_eq!(
        env.run(&["progenes", "db", "list"]).out,
        "No Neon branches found.\n"
    );
}

// ---------------------------------------------------------------- delete

fn delete_argv(id: &str) -> [String; 6] {
    ["neon", "branches", "delete", id, "--project-id", "proj"].map(str::to_owned)
}

#[test]
fn delete_removes_the_branch_by_id() {
    let env = Env::new(Some("feat/x"));
    env.origin_head(None);
    env.github(None);
    env.neon_list(&serde_json::json!([
        main_branch(),
        branch("br-x", "preview/feat/x")
    ]));
    env.fake.on(delete_argv("br-x"), Output::ok(""));
    let run = env.run(&["progenes", "db", "delete"]);
    assert_eq!(run.ok(), Status::Success);
    assert_eq!(run.out, "✓ Deleted Neon branch: preview/feat/x (br-x)\n");
    assert_eq!(
        env.mutations(),
        ["neon branches delete br-x --project-id proj"]
    );

    let doc = env.run(&["progenes", "db", "delete", "--json"]).json();
    assert_eq!(doc["deleted"], true);
    assert_eq!(doc["neon_branch"], "preview/feat/x");
    assert_eq!(doc["branch"]["id"], "br-x");
    env.fake.assert_no_unexpected();
}

#[test]
fn delete_dry_run_does_not_delete() {
    let env = Env::new(Some("feat/x"));
    env.origin_head(None);
    env.github(None);
    env.neon_list(&serde_json::json!([branch("br-x", "preview/feat/x")]));
    let doc = env
        .run(&["progenes", "db", "delete", "--dry-run", "--json"])
        .json();
    assert_eq!(doc["dry_run"], true);
    assert_eq!(doc["deleted"], false);
    assert_eq!(doc["branch"]["id"], "br-x");
    let run = env.run(&["progenes", "db", "delete", "--dry-run"]);
    assert!(
        run.out
            .contains("Would delete Neon branch preview/feat/x (br-x)")
    );
    assert_eq!(env.mutations(), NONE);
    env.fake.assert_no_unexpected();
}

#[test]
fn delete_and_reset_refuse_main_the_default_branch_and_protected_neon_branches() {
    for (branch_name, default) in [("main", None), ("develop", Some("develop"))] {
        let env = Env::new(Some(branch_name));
        env.origin_head(default);
        env.github(default);
        let run = env.run(&["progenes", "db", "delete", "--json"]);
        assert_eq!(run.error_kind(), "refused");
        let run = env.run(&["progenes", "db", "reset", "--json"]);
        assert_eq!(run.error_kind(), "refused");
        assert_eq!(env.neon_calls(), NONE);
        assert_eq!(env.mutations(), NONE);
        let run = env.run(&["progenes", "db", "delete"]);
        assert!(
            run.status
                .unwrap_err()
                .to_string()
                .contains("it is main or the default branch")
        );
    }

    // A Neon branch that is default or protected under the preview name.
    let mut env = Env::new(Some("main-copy"));
    env.config = Config::from_vars([("NEON_PROJECT_ID", "proj"), ("DB_BRANCH_PREFIX", "")]);
    env.origin_head(None);
    env.github(None);
    let mut protected = branch("br-p", "main-copy");
    protected["protected"] = true.into();
    env.neon_list(&serde_json::json!([protected]));
    assert_eq!(
        env.run(&["progenes", "db", "delete", "--json"])
            .error_kind(),
        "refused"
    );
    assert_eq!(
        env.run(&["progenes", "db", "reset", "--json"]).error_kind(),
        "refused"
    );
    assert_eq!(env.mutations(), NONE);
    env.fake.assert_no_unexpected();
}

#[test]
fn delete_reads_the_default_branch_from_github_first() {
    // GitHub says develop, origin/HEAD is stale (master): refused, with a
    // warning on stderr that suggests updating origin/HEAD.
    let env = Env::new(Some("develop"));
    env.origin_head(Some("master"));
    env.github(Some("develop"));
    let run = env.run(&["progenes", "db", "delete", "--json"]);
    assert_eq!(run.error_kind(), "refused");
    assert!(
        run.err.contains("origin/HEAD points to master"),
        "{}",
        run.err
    );
    assert!(
        run.err.contains("git remote set-head origin --auto"),
        "{}",
        run.err
    );
    assert_eq!(
        env.default_branch_calls()[0],
        "gh repo view --json nameWithOwner,defaultBranchRef"
    );
    assert_eq!(env.mutations(), NONE);
    env.fake.assert_no_unexpected();

    // The stale origin/HEAD names the current branch, GitHub does not: allowed.
    let env = Env::new(Some("master"));
    env.origin_head(Some("master"));
    env.github(Some("main"));
    env.neon_list(&serde_json::json!([branch("br-m", "preview/master")]));
    env.fake.on(delete_argv("br-m"), Output::ok(""));
    let run = env.run(&["progenes", "db", "delete", "--json"]);
    assert_eq!(run.ok(), Status::Success, "{}", run.out);
    assert!(
        run.err.contains("git remote set-head origin --auto"),
        "{}",
        run.err
    );
    // stdout stays one JSON document.
    assert_eq!(run.json()["deleted"], true);
    env.fake.assert_no_unexpected();
}

#[test]
fn delete_falls_back_to_origin_head_without_github() {
    let env = Env::new(Some("develop"));
    env.origin_head(Some("develop"));
    env.fake
        .on(GH_REPO_VIEW, Output::failure(1, "gh: not logged in"));
    let run = env.run(&["progenes", "db", "reset", "--json"]);
    assert_eq!(run.error_kind(), "refused");
    assert!(run.err.contains("GitHub unavailable"), "{}", run.err);
    assert_eq!(env.mutations(), NONE);

    // gh not installed at all.
    let env = Env::new(Some("develop"));
    env.origin_head(Some("develop"));
    env.fake.on_spawn_error(GH_REPO_VIEW, "gh: not found");
    let run = env.run(&["progenes", "db", "delete", "--json"]);
    assert_eq!(run.error_kind(), "refused");
    env.fake.assert_no_unexpected();
}

#[test]
fn delete_of_a_missing_branch_fails_with_not_found() {
    let env = Env::new(Some("feat/x"));
    env.origin_head(None);
    env.github(None);
    env.neon_list(&serde_json::json!([main_branch()]));
    let run = env.run(&["progenes", "db", "delete", "--json"]);
    assert_eq!(run.error_kind(), "not_found");
    assert_eq!(env.mutations(), NONE);
}

#[test]
fn delete_failure_is_reported() {
    let env = Env::new(Some("feat/x"));
    env.origin_head(None);
    env.github(None);
    env.neon_list(&serde_json::json!([branch("br-x", "preview/feat/x")]));
    env.fake
        .on(delete_argv("br-x"), Output::failure(1, "permission denied"));
    let run = env.run(&["progenes", "db", "delete", "--json"]);
    assert_eq!(run.error_kind(), "neon");
    assert!(run.out.contains("permission denied"));
}

// ---------------------------------------------------------------- reset

#[test]
fn reset_deletes_then_recreates_and_syncs() {
    let env = Env::new(Some("feat/x"));
    env.origin_head(None);
    env.github(None);
    env.neon_list(&serde_json::json!([
        main_branch(),
        branch("br-old", "preview/feat/x")
    ]));
    env.fake.on(delete_argv("br-old"), Output::ok(""));
    env.create("preview/feat/x", created("br-new", "preview/feat/x"));
    env.connection_strings("preview/feat/x");

    let run = env.run(&["progenes", "db", "reset", "--json"]);
    assert_eq!(run.ok(), Status::Success);
    run.assert_no_secret();
    let doc = run.json();
    assert_eq!(doc["deleted"]["id"], "br-old");
    assert_eq!(doc["sync"]["neon_branch"]["action"], "create");
    assert_eq!(doc["sync"]["neon_branch"]["id"], "br-new");
    assert_eq!(doc["sync"]["env_file_created"], "empty");
    // One list (before the deletion), then delete, create, URLs; no `mise run`.
    assert_eq!(
        env.neon_calls(),
        [
            LIST.join(" "),
            "neon branches delete br-old --project-id proj".to_owned(),
            "neon branches create --project-id proj --name preview/feat/x --parent main --output json".to_owned(),
            "neon connection-string preview/feat/x --project-id proj --pooled".to_owned(),
            "neon connection-string preview/feat/x --project-id proj".to_owned(),
        ]
    );
    assert!(
        env.read(".env.local")
            .contains("POSTGRES_DATABASE=\"neondb\"")
    );
    env.fake.assert_no_unexpected();
}

#[test]
fn reset_of_a_missing_branch_just_syncs() {
    let env = Env::new(Some("feat/x"));
    env.origin_head(None);
    env.github(None);
    env.neon_list(&serde_json::json!([main_branch()]));
    env.create("preview/feat/x", created("br-new", "preview/feat/x"));
    env.connection_strings("preview/feat/x");
    let run = env.run(&["progenes", "db", "reset"]);
    assert_eq!(run.ok(), Status::Success);
    assert!(
        run.err
            .contains("No Neon branch preview/feat/x yet, nothing to delete")
    );
    assert!(
        run.out
            .contains("✓ .env.local updated with Neon branch credentials")
    );
    assert!(!env.mutations().iter().any(|l| l.contains("delete")));
    env.fake.assert_no_unexpected();
}

#[test]
fn reset_dry_run_and_refusal_change_nothing() {
    let env = Env::new(Some("feat/x"));
    env.origin_head(None);
    env.github(None);
    env.neon_list(&serde_json::json!([branch("br-old", "preview/feat/x")]));
    let doc = env
        .run(&["progenes", "db", "reset", "--dry-run", "--json"])
        .json();
    assert_eq!(doc["dry_run"], true);
    assert_eq!(doc["deleted"]["id"], "br-old");
    assert_eq!(doc["sync"]["dry_run"], true);
    assert_eq!(doc["sync"]["neon_branch"]["action"], "create");
    let run = env.run(&["progenes", "db", "reset", "--dry-run"]);
    assert!(run.out.starts_with("Dry run: nothing was changed.\nWould delete Neon branch preview/feat/x (br-old)\nWould create Neon branch preview/feat/x from main\n"), "{}", run.out);
    assert_eq!(env.mutations(), NONE);
    assert!(!env.path(".env.local").exists());

    let env = Env::new(Some("main"));
    let run = env.run(&["progenes", "db", "reset", "--json"]);
    assert_eq!(run.error_kind(), "refused");
    assert!(env.fake.call_lines().iter().all(|l| l.starts_with("git ")));
}

#[test]
fn reset_says_the_branch_is_gone_when_the_recreation_fails() {
    let env = Env::new(Some("feat/x"));
    env.origin_head(None);
    env.github(None);
    env.neon_list(&serde_json::json!([branch("br-old", "preview/feat/x")]));
    env.fake.on(delete_argv("br-old"), Output::ok(""));
    env.create("preview/feat/x", Output::failure(1, "quota exceeded"));
    let run = env.run(&["progenes", "db", "reset", "--json"]);
    assert_eq!(run.error_kind(), "neon");
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("br-old) was deleted"), "{message}");
    assert!(message.contains("quota exceeded"), "{message}");
}

#[test]
fn reset_retries_the_creation_while_the_project_is_locked() {
    use std::sync::Mutex;
    use std::time::Duration;

    let env = Env::new(Some("feat/x"));
    env.origin_head(None);
    env.github(None);
    env.neon_list(&serde_json::json!([branch("br-old", "preview/feat/x")]));
    env.fake.on(delete_argv("br-old"), Output::ok(""));
    let locked = || Output::failure(1, "ERROR: project has running operations (423 Locked)");
    let create = [
        "neon",
        "branches",
        "create",
        "--project-id",
        "proj",
        "--name",
        "preview/feat/x",
        "--parent",
        "main",
        "--output",
        "json",
    ];
    env.fake.on_once(create, locked());
    env.fake.on_once(create, locked());
    env.create("preview/feat/x", created("br-new", "preview/feat/x"));
    env.connection_strings("preview/feat/x");

    let slept = Mutex::new(Vec::new());
    let mut out = Vec::new();
    let mut err = Vec::new();
    let report = {
        let mut ctx = Context {
            runner: &env.fake,
            cwd: env.cwd().to_path_buf(),
            config: env.config.clone(),
            out: &mut out,
            err: &mut err,
            ui: &mut NoUi,
        };
        progenes_cli::cmd::db::reset::reset(&mut ctx, false, &|d: Duration| {
            slept.lock().unwrap().push(d);
        })
        .map_err(|f| f.error)
        .unwrap()
    };
    assert_eq!(
        report.sync.neon_branch.unwrap().id.as_deref(),
        Some("br-new")
    );
    assert_eq!(
        *slept.lock().unwrap(),
        [Duration::from_secs(1), Duration::from_secs(2)]
    );
    let err = String::from_utf8(err).unwrap();
    assert_eq!(
        err.matches("Neon project locked, retrying").count(),
        2,
        "{err}"
    );
    env.fake.assert_no_unexpected();
}
