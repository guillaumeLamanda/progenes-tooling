//! Typed `neon` (neonctl) client over a [`Runner`], and the git → Neon branch
//! naming rule shared with the `db:*` scripts and the neon-cleanup workflow.
//!
//! Branches are deleted by ID only. The project ID is always passed in by the
//! caller (it comes from configuration).

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use super::exec::{Cmd, CommandError, Runner};

/// Neon branch name for `git_branch`: `prefix + git_branch` with every byte
/// outside `[A-Za-z0-9/._-]` replaced by `-`, prefix included.
///
/// Byte-wise like the bash `neon_branch_name` (which runs under `LC_ALL=C`):
/// a multi-byte UTF-8 character becomes one dash per byte (`café` → `caf--`).
/// The default prefix (`preview/`) is the caller's business.
#[must_use]
pub fn neon_branch_name(prefix: &str, git_branch: &str) -> String {
    prefix
        .bytes()
        .chain(git_branch.bytes())
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-') {
                char::from(b)
            } else {
                '-'
            }
        })
        .collect()
}

/// Whether `err` is a `neon` failure caused by a lock on the project or the
/// branch (HTTP 423, "locked"): another operation is running, retrying later
/// may succeed. Only the command's stderr is looked at (case-insensitive), never
/// the context (branch IDs could contain `423`).
#[must_use]
pub fn is_locked_error(err: &anyhow::Error) -> bool {
    err.chain()
        .filter_map(|e| e.downcast_ref::<CommandError>())
        .any(|e| {
            let stderr = e.stderr.to_ascii_lowercase();
            stderr.contains("423") || stderr.contains("locked")
        })
}

/// A Neon branch as `neon branches list --output json` describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NeonBranch {
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
    /// `default` or the legacy `primary` flag.
    pub default: bool,
    pub protected: bool,
    /// `current_state` (`ready`, `archived`, `init`…), `"unknown"` if absent.
    pub state: String,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

impl NeonBranch {
    /// Whether cleanup may offer this branch: not default/primary, not
    /// protected, not named `main` (the `db:cleanup` filter).
    #[must_use]
    pub fn is_deletable(&self) -> bool {
        !self.default && !self.protected && self.name != "main"
    }

    /// Whether Neon reports the branch as archived.
    #[must_use]
    pub fn is_archived(&self) -> bool {
        self.state == "archived"
    }
}

/// Tolerant wire shape: unknown fields ignored, every flag optional.
#[derive(Deserialize)]
struct RawBranch {
    id: String,
    name: String,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    default: Option<bool>,
    #[serde(default)]
    primary: Option<bool>,
    #[serde(default)]
    protected: Option<bool>,
    #[serde(default)]
    current_state: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
}

impl From<RawBranch> for NeonBranch {
    fn from(raw: RawBranch) -> Self {
        Self {
            id: raw.id,
            name: raw.name,
            parent_id: raw.parent_id,
            default: raw.default.unwrap_or(false) || raw.primary.unwrap_or(false),
            protected: raw.protected.unwrap_or(false),
            state: raw.current_state.unwrap_or_else(|| "unknown".to_owned()),
            created_at: raw.created_at,
            updated_at: raw.updated_at,
        }
    }
}

/// `neon branches create --output json` answers `{ "branch": {…}, "endpoints": […], … }`.
#[derive(Deserialize)]
struct RawCreate {
    branch: RawBranch,
}

/// Parses `neon branches list --output json`.
///
/// # Errors
///
/// When the JSON is not an array of objects with `id` and `name`.
pub fn parse_branches(bytes: &[u8]) -> anyhow::Result<Vec<NeonBranch>> {
    let raw: Vec<RawBranch> =
        serde_json::from_slice(bytes).context("cannot parse the Neon branch list")?;
    Ok(raw.into_iter().map(NeonBranch::from).collect())
}

/// `neon` client.
#[derive(Clone)]
pub struct Neon<'a> {
    runner: &'a dyn Runner,
}

impl std::fmt::Debug for Neon<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Neon").finish_non_exhaustive()
    }
}

impl<'a> Neon<'a> {
    pub fn new(runner: &'a dyn Runner) -> Self {
        Self { runner }
    }

    /// Runs `neon <args>` and fails with its stderr on a non-zero exit.
    fn checked(&self, cmd: &Cmd) -> anyhow::Result<Vec<u8>> {
        Ok(self.runner.run(cmd)?.check(cmd)?.stdout)
    }

    /// `neon branches list --project-id <id> --output json`.
    ///
    /// # Errors
    ///
    /// When `neon` fails (the error carries its stderr) or prints unexpected JSON.
    pub fn branches(&self, project_id: &str) -> anyhow::Result<Vec<NeonBranch>> {
        let cmd = Cmd::new("neon").args([
            "branches",
            "list",
            "--project-id",
            project_id,
            "--output",
            "json",
        ]);
        let stdout = self.checked(&cmd).context("cannot list Neon branches")?;
        parse_branches(&stdout).with_context(|| format!("unexpected output from `{cmd}`"))
    }

    /// The branch named exactly `name`, if any (the bash `neon_branch_exists`).
    ///
    /// # Errors
    ///
    /// As [`Neon::branches`].
    pub fn find_by_name(&self, project_id: &str, name: &str) -> anyhow::Result<Option<NeonBranch>> {
        Ok(self
            .branches(project_id)?
            .into_iter()
            .find(|b| b.name == name))
    }

    /// `neon branches create --project-id <id> --name <name> --parent <parent> --output json`.
    ///
    /// Returns the created branch, or `None` when the command succeeded but
    /// its JSON could not be read (the branch exists; do not retry).
    ///
    /// # Errors
    ///
    /// When `neon` fails; the error carries its stderr.
    pub fn create(
        &self,
        project_id: &str,
        name: &str,
        parent: &str,
    ) -> anyhow::Result<Option<NeonBranch>> {
        let cmd = Cmd::new("neon").args([
            "branches",
            "create",
            "--project-id",
            project_id,
            "--name",
            name,
            "--parent",
            parent,
            "--output",
            "json",
        ]);
        let stdout = self
            .checked(&cmd)
            .with_context(|| format!("cannot create Neon branch {name}"))?;
        Ok(serde_json::from_slice::<RawCreate>(&stdout)
            .ok()
            .map(|c| c.branch.into()))
    }

    /// `neon branches delete <id> --project-id <project>`. Always by ID.
    ///
    /// # Errors
    ///
    /// When `neon` fails; the error carries its stderr.
    pub fn delete_by_id(&self, project_id: &str, id: &str) -> anyhow::Result<()> {
        let cmd = Cmd::new("neon").args(["branches", "delete", id, "--project-id", project_id]);
        self.checked(&cmd)
            .with_context(|| format!("cannot delete Neon branch {id}"))?;
        Ok(())
    }

    /// `neon connection-string <branch> --project-id <id> [--pooled]`, trimmed.
    ///
    /// # Errors
    ///
    /// When `neon` fails (the error carries its stderr) or prints nothing.
    pub fn connection_string(
        &self,
        project_id: &str,
        branch_name: &str,
        pooled: bool,
    ) -> anyhow::Result<String> {
        let mut cmd =
            Cmd::new("neon").args(["connection-string", branch_name, "--project-id", project_id]);
        if pooled {
            cmd = cmd.arg("--pooled");
        }
        let stdout = self
            .checked(&cmd)
            .with_context(|| format!("cannot get the connection string of {branch_name}"))?;
        let url = String::from_utf8_lossy(&stdout).trim().to_owned();
        anyhow::ensure!(!url.is_empty(), "`{cmd}` printed no connection string");
        Ok(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::exec::{FakeRunner, Output};

    const LIST: &str = include_str!("../../tests/fixtures/neon/branches-list.json");
    const CREATE: &str = include_str!("../../tests/fixtures/neon/branch-create.json");

    #[test]
    fn branch_name_parity_with_neon_lib_sh() {
        let p = "preview/";
        assert_eq!(
            neon_branch_name(p, "feat/image-zoom"),
            "preview/feat/image-zoom"
        );
        assert_eq!(
            neon_branch_name(p, "fix: two words"),
            "preview/fix--two-words"
        );
        assert_eq!(neon_branch_name(p, "café"), "preview/caf--");
        assert_eq!(neon_branch_name("", "feat/x"), "feat/x");
        assert_eq!(neon_branch_name("dev/", "feat/x"), "dev/feat/x");
    }

    #[test]
    fn branch_name_is_byte_wise_and_sanitizes_prefix() {
        // 3-byte and 4-byte UTF-8 characters: one dash per byte.
        assert_eq!(neon_branch_name("", "a✓b"), "a---b");
        assert_eq!(neon_branch_name("", "🚀"), "----");
        assert_eq!(neon_branch_name("", "A-z_0.9/~^:@{}"), "A-z_0.9/------");
        assert_eq!(neon_branch_name("my pre/", "x"), "my-pre/x");
    }

    #[test]
    fn parses_list_tolerantly() {
        let branches = parse_branches(LIST.as_bytes()).unwrap();
        assert_eq!(branches.len(), 6);
        let by_id = |id: &str| branches.iter().find(|b| b.id == id).unwrap();

        let main = by_id("br-main-123456");
        assert!(main.default && !main.is_deletable());
        assert_eq!(main.parent_id, None);
        assert_eq!(main.updated_at.as_deref(), Some("2026-12-14T09:00:00Z"));

        let staging = by_id("br-staging-222222");
        assert!(staging.protected && !staging.is_deletable());
        assert_eq!(staging.parent_id.as_deref(), Some("br-main-123456"));

        let preview = by_id("br-preview-333333");
        assert_eq!(preview.name, "preview/feat/image-zoom");
        assert!(preview.is_deletable() && !preview.is_archived());

        let archived = by_id("br-archived-444444");
        assert!(archived.is_archived() && archived.is_deletable());

        // Legacy `primary` only, no `default`.
        assert!(by_id("br-legacy-555555").default);

        let sparse = by_id("br-sparse-666666");
        assert_eq!(sparse.state, "unknown");
        assert_eq!(
            (sparse.created_at.as_ref(), sparse.updated_at.as_ref()),
            (None, None)
        );
        assert!(sparse.is_deletable());

        assert!(parse_branches(b"{\"branches\": []}").is_err());
    }

    #[test]
    fn main_by_name_is_never_deletable() {
        let mut branch = parse_branches(LIST.as_bytes()).unwrap().remove(2);
        branch.name = "main".into();
        assert!(!branch.is_deletable());
    }

    #[test]
    fn branches_and_find_by_name() {
        let fake = FakeRunner::new();
        fake.on(
            [
                "neon",
                "branches",
                "list",
                "--project-id",
                "proj-test",
                "--output",
                "json",
            ],
            Output::ok(LIST),
        );
        let neon = Neon::new(&fake);
        assert_eq!(neon.branches("proj-test").unwrap().len(), 6);
        let found = neon
            .find_by_name("proj-test", "preview/old-feature")
            .unwrap();
        assert_eq!(found.unwrap().id, "br-archived-444444");
        assert_eq!(
            neon.find_by_name("proj-test", "preview/nope").unwrap(),
            None
        );
        fake.assert_no_unexpected();
    }

    #[test]
    fn list_failure_carries_stderr() {
        let fake = FakeRunner::new();
        fake.on_prefix(
            ["neon", "branches", "list"],
            Output::failure(1, "Unauthorized\n"),
        );
        let err = Neon::new(&fake).branches("p").unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("cannot list Neon branches"), "{text}");
        assert!(text.contains("Unauthorized"), "{text}");
    }

    #[test]
    fn create_argv_and_result() {
        let fake = FakeRunner::new();
        let argv = [
            "neon",
            "branches",
            "create",
            "--project-id",
            "proj-test",
            "--name",
            "preview/feat/x",
            "--parent",
            "main",
            "--output",
            "json",
        ];
        fake.on_once(argv, Output::ok(CREATE))
            .on_once(argv, Output::ok("not json"))
            .on(argv, Output::failure(1, "branch already exists"));
        let neon = Neon::new(&fake);
        let created = neon
            .create("proj-test", "preview/feat/x", "main")
            .unwrap()
            .unwrap();
        assert_eq!(created.id, "br-new-777777");
        assert_eq!(created.state, "init");
        assert_eq!(
            neon.create("proj-test", "preview/feat/x", "main").unwrap(),
            None
        );
        let err = neon
            .create("proj-test", "preview/feat/x", "main")
            .unwrap_err();
        assert!(format!("{err:#}").contains("branch already exists"));
        fake.assert_no_unexpected();
    }

    #[test]
    fn delete_by_id_argv_and_error() {
        let fake = FakeRunner::new();
        fake.on(
            ["neon", "branches", "delete", "br-ok", "--project-id", "p"],
            Output::ok("{}"),
        )
        .on_prefix(
            ["neon", "branches", "delete", "br-bad"],
            Output::failure(1, "boom"),
        );
        let neon = Neon::new(&fake);
        neon.delete_by_id("p", "br-ok").unwrap();
        let err = neon.delete_by_id("p", "br-bad").unwrap_err();
        let text = format!("{err:#}");
        assert!(
            text.contains("cannot delete Neon branch br-bad") && text.contains("boom"),
            "{text}"
        );
        assert!(!is_locked_error(&err));
    }

    #[test]
    fn locked_errors_are_recognised_from_stderr_only() {
        let fake = FakeRunner::new();
        fake.on_prefix(
            ["neon", "branches", "delete", "br-a"],
            Output::failure(1, "ERROR: Request failed with status code 423"),
        )
        .on_prefix(
            ["neon", "branches", "delete", "br-b"],
            Output::failure(1, "project already has running operations, scheduling of new ones is prohibited: LOCKED"),
        )
        .on_prefix(
            ["neon", "branches", "delete", "br-423"],
            Output::failure(1, "not found"),
        );
        let neon = Neon::new(&fake);
        assert!(is_locked_error(
            &neon.delete_by_id("p", "br-a").unwrap_err()
        ));
        assert!(is_locked_error(
            &neon.delete_by_id("p", "br-b").unwrap_err()
        ));
        assert!(
            !is_locked_error(&neon.delete_by_id("p", "br-423").unwrap_err()),
            "the ID in the context does not count"
        );
        assert!(!is_locked_error(&anyhow::anyhow!("423 locked")));
    }

    #[test]
    fn connection_strings_pooled_and_direct() {
        let fake = FakeRunner::new();
        fake.on(
            [
                "neon",
                "connection-string",
                "preview/x",
                "--project-id",
                "p",
                "--pooled",
            ],
            Output::ok("postgresql://u:p@ep-1-pooler.neon.tech/db?sslmode=require\n"),
        )
        .on(
            [
                "neon",
                "connection-string",
                "preview/x",
                "--project-id",
                "p",
            ],
            Output::ok("postgresql://u:p@ep-1.neon.tech/db?sslmode=require\n"),
        )
        .on(
            ["neon", "connection-string", "empty", "--project-id", "p"],
            Output::ok("\n"),
        );
        let neon = Neon::new(&fake);
        assert_eq!(
            neon.connection_string("p", "preview/x", true).unwrap(),
            "postgresql://u:p@ep-1-pooler.neon.tech/db?sslmode=require"
        );
        assert_eq!(
            neon.connection_string("p", "preview/x", false).unwrap(),
            "postgresql://u:p@ep-1.neon.tech/db?sslmode=require"
        );
        assert!(neon.connection_string("p", "empty", false).is_err());
        fake.assert_no_unexpected();
    }
}
