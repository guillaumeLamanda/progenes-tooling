//! `progenes db sync` (alias `mise run db`): point the env file at the
//! database of the current git branch.
//!
//! On `main` (exactly; not another default branch): `vc env pull <file> --yes`.
//! Any other branch: reuse or create the Neon branch `DB_BRANCH_PREFIX + branch`
//! (from `NEON_PARENT_BRANCH`), read its pooled and direct connection strings
//! and write the 12 keys of [`ENV_KEYS`] into `DB_ENV_FILE` (created from
//! `.env` when missing). Connection strings and passwords are never printed.

use std::path::PathBuf;

use anyhow::{Context as _, bail, ensure};
use percent_encoding::percent_decode_str;
use serde::Serialize;
use url::Url;

use super::{ActionArgs, CurrentBranch, Failure, KindExt as _, current_branch, finish};
use crate::cmd::{Context, Status};
use crate::envfile::{self, Created};
use crate::execute::neon_retry::{RETRY_DELAYS, Sleeper};
use crate::sys::neon::{Neon, NeonBranch, is_locked_error, neon_branch_name};
use crate::sys::serde_path;
use crate::sys::vercel::Vercel;

pub const HELP: &str = "\
Examples:
  progenes db sync                    # create or reuse the branch, write .env.local
  progenes db sync --dry-run --json   # what would be done, as JSON
  progenes db sync --json             # report: branch, env file, keys written

On main the env file is pulled from Vercel instead (any other default branch gets a Neon branch).
Never prompts. Exit codes: 0 done, 1 error, 2 invalid usage (with --json: {\"error\": {...}} on stdout).
See skills/progenes/references/cli-contract.md.";

/// The keys written for a Neon branch: a superset of what Prisma, Drizzle
/// and Payload projects read (extra keys are harmless). Same list and order
/// as the bash `db:sync`.
pub const ENV_KEYS: [&str; 12] = [
    "DATABASE_URL",
    "DIRECT_DATABASE_URL",
    "POSTGRES_URL",
    "POSTGRES_PRISMA_URL",
    "POSTGRES_URL_NON_POOLING",
    "POSTGRES_DATABASE_URL",
    "POSTGRES_DATABASE_URL_UNPOOLED",
    "POSTGRES_USER",
    "POSTGRES_PASSWORD",
    "POSTGRES_HOST",
    "POSTGRES_PGHOST_UNPOOLED",
    "POSTGRES_DATABASE",
];

/// Parts of a `postgres(ql)://user:password@host[:port]/database?…` URL,
/// percent-decoded (except the host).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub user: String,
    pub password: String,
    /// `host` or `host:port`, as in the URL.
    pub host: String,
    pub database: String,
}

/// Parses a connection string. The error never contains the URL (it holds
/// the password).
///
/// # Errors
///
/// When the URL does not parse, is not `postgres://`/`postgresql://`, or
/// lacks a user, password, host or database.
pub fn parse_connection(url: &str) -> anyhow::Result<Connection> {
    let parsed = Url::parse(url).map_err(|e| anyhow::anyhow!("invalid URL ({e})"))?;
    ensure!(
        matches!(parsed.scheme(), "postgres" | "postgresql"),
        "unexpected scheme {:?} (expected postgres or postgresql)",
        parsed.scheme()
    );
    let decode = |s: &str, what: &str| -> anyhow::Result<String> {
        let text = percent_decode_str(s)
            .decode_utf8()
            .map_err(|_| anyhow::anyhow!("the {what} is not valid UTF-8 once decoded"))?
            .into_owned();
        ensure!(!text.is_empty(), "no {what}");
        Ok(text)
    };
    let user = decode(parsed.username(), "user")?;
    let password = decode(parsed.password().unwrap_or(""), "password")?;
    let Some(host) = parsed.host_str().filter(|h| !h.is_empty()) else {
        bail!("no host");
    };
    let host = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    let database = decode(parsed.path().trim_start_matches('/'), "database")?;
    Ok(Connection {
        user,
        password,
        host,
        database,
    })
}

/// `url` unchanged when its query has an `sslmode` parameter, else with
/// `sslmode=require` appended to the query (bash parity, without the bash's
/// second `?` when a query already exists).
///
/// # Errors
///
/// When the URL does not parse (the message does not contain it).
pub fn with_sslmode(url: &str) -> anyhow::Result<String> {
    let mut parsed = Url::parse(url).map_err(|e| anyhow::anyhow!("invalid URL ({e})"))?;
    if parsed.query_pairs().any(|(k, _)| k == "sslmode") {
        return Ok(url.to_owned());
    }
    parsed.query_pairs_mut().append_pair("sslmode", "require");
    Ok(parsed.into())
}

/// What [`env_values`] computes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvValues {
    /// The [`ENV_KEYS`] with their values, in order.
    pub pairs: Vec<(&'static str, String)>,
    pub direct: Connection,
    pub pooled: Connection,
}

/// The `(key, value)` pairs of [`ENV_KEYS`] for a branch's pooled and direct
/// connection strings, and the parsed direct and pooled parts.
///
/// # Errors
///
/// When either URL does not parse; the message says which one.
pub fn env_values(pooled: &str, direct: &str) -> anyhow::Result<EnvValues> {
    let d = parse_connection(direct).context("cannot parse the direct connection string")?;
    let p = parse_connection(pooled).context("cannot parse the pooled connection string")?;
    let direct_ssl = with_sslmode(direct).context("cannot parse the direct connection string")?;
    let values = [
        pooled.to_owned(),
        direct_ssl,
        pooled.to_owned(),
        pooled.to_owned(),
        direct.to_owned(),
        pooled.to_owned(),
        direct.to_owned(),
        d.user.clone(),
        d.password.clone(),
        p.host.clone(),
        d.host.clone(),
        d.database.clone(),
    ];
    Ok(EnvValues {
        pairs: ENV_KEYS.into_iter().zip(values).collect(),
        direct: d,
        pooled: p,
    })
}

/// Where the database comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Vercel,
    Neon,
}

/// Done (or, in a dry run, planned) to the Neon branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BranchAction {
    Reuse,
    Create,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NeonTarget {
    pub name: String,
    /// `None` in a dry run that would create it, or when `neon` did not
    /// print the created branch.
    pub id: Option<String>,
    pub action: BranchAction,
    /// Parent branch name of a created branch.
    pub parent: Option<String>,
}

/// Hosts and database written (never the password).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectionSummary {
    pub user: String,
    pub pooled_host: String,
    pub direct_host: String,
    pub database: String,
}

/// `db sync --json` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    pub dry_run: bool,
    pub git_branch: String,
    pub source: Source,
    /// `None` for Vercel.
    pub neon_branch: Option<NeonTarget>,
    /// `DB_ENV_FILE` as configured (relative to the working directory).
    #[serde(serialize_with = "serde_path::lossy")]
    pub env_file: PathBuf,
    /// Set when the env file did not exist (and was, or would be, created).
    /// Always `None` for Vercel (`vc` writes the file).
    pub env_file_created: Option<Created>,
    /// Keys written (or to write); empty for Vercel.
    pub keys: Vec<&'static str>,
    /// `None` for Vercel and in a dry run.
    pub connection: Option<ConnectionSummary>,
}

/// Runs `db sync`.
///
/// # Errors
///
/// Without `--json`: any failure (missing project, git, Neon, Vercel, env file).
pub fn run(args: ActionArgs, ctx: &mut Context<'_>) -> anyhow::Result<Status> {
    let result = super::require_project(ctx).and_then(|project| {
        let current = current_branch(ctx)?;
        sync(
            ctx,
            &project,
            &current,
            args.dry_run,
            false,
            &std::thread::sleep,
        )
    });
    finish(
        ctx,
        args.json,
        result,
        |r, ctx| write_human(r, ctx.out),
        |_| Status::Success,
    )
}

/// The sync itself, shared with `db reset`. `assume_missing` skips the
/// lookup (a dry-run reset: the branch would be deleted first). Progress
/// goes to `ctx.err`.
///
/// # Errors
///
/// A tagged [`Failure`] at the first step that fails; nothing after it runs.
pub fn sync(
    ctx: &mut Context<'_>,
    project: &str,
    current: &CurrentBranch,
    dry_run: bool,
    assume_missing: bool,
    sleep: &Sleeper<'_>,
) -> Result<SyncReport, Failure> {
    let env_file = ctx.config.db_env_file.clone();
    if current.uses_vercel_env() {
        return pull_from_vercel(ctx, current, env_file, dry_run);
    }
    let runner = ctx.runner;
    let neon = Neon::new(runner);
    let parent = ctx.config.neon_parent_branch.clone();
    let name = neon_branch_name(&ctx.config.db_branch_prefix, &current.name);
    progress(ctx, &format!("Checking Neon branch: {name}"))?;
    let existing = if assume_missing {
        None
    } else {
        neon.find_by_name(project, &name).kind("neon")?
    };
    let target = match existing {
        Some(branch) => {
            progress(ctx, &format!("Reusing existing Neon branch: {name}"))?;
            NeonTarget {
                name: name.clone(),
                id: Some(branch.id),
                action: BranchAction::Reuse,
                parent: None,
            }
        }
        None if dry_run => NeonTarget {
            name: name.clone(),
            id: None,
            action: BranchAction::Create,
            parent: Some(parent),
        },
        None => {
            progress(ctx, &format!("Creating Neon branch {name} from {parent}…"))?;
            let created = create_with_retry(ctx, &neon, project, &name, &parent, sleep)?;
            progress(ctx, "✓ Neon branch created")?;
            NeonTarget {
                name: name.clone(),
                id: created.map(|b| b.id),
                action: BranchAction::Create,
                parent: Some(parent),
            }
        }
    };

    let path = ctx.cwd.join(&env_file);
    let seed = ctx.cwd.join(".env");
    let would_create = if path.exists() {
        None
    } else if seed.is_file() {
        Some(Created::FromSeed)
    } else {
        Some(Created::Empty)
    };
    let mut report = SyncReport {
        dry_run,
        git_branch: current.name.clone(),
        source: Source::Neon,
        neon_branch: Some(target),
        env_file: env_file.clone(),
        env_file_created: would_create,
        keys: ENV_KEYS.to_vec(),
        connection: None,
    };
    if dry_run {
        return Ok(report);
    }

    progress(ctx, "Fetching connection strings…")?;
    let pooled = neon.connection_string(project, &name, true).kind("neon")?;
    let direct = neon.connection_string(project, &name, false).kind("neon")?;
    let EnvValues {
        pairs: values,
        direct: d,
        pooled: p,
    } = env_values(&pooled, &direct).kind("connection_string")?;
    match would_create {
        Some(Created::FromSeed) => progress(
            ctx,
            &format!("{} not found, creating it from .env", env_file.display()),
        )?,
        Some(Created::Empty) => progress(
            ctx,
            &format!(
                "{} not found (no .env either), creating it",
                env_file.display()
            ),
        )?,
        None => {}
    }
    progress(ctx, &format!("Updating {}…", env_file.display()))?;
    let pairs: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let updated = envfile::update_file(&path, &seed, &pairs)
        .with_context(|| format!("cannot update {}", env_file.display()))
        .kind("env_file")?;
    report.env_file_created = updated.created;
    report.connection = Some(ConnectionSummary {
        user: d.user,
        pooled_host: p.host,
        direct_host: d.host,
        database: d.database,
    });
    Ok(report)
}

fn pull_from_vercel(
    ctx: &mut Context<'_>,
    current: &CurrentBranch,
    env_file: PathBuf,
    dry_run: bool,
) -> Result<SyncReport, Failure> {
    if !dry_run {
        progress(
            ctx,
            &format!(
                "On {} - pulling env vars from Vercel into {}…",
                current.name,
                env_file.display()
            ),
        )?;
        Vercel::new(ctx.runner)
            .env_pull(&ctx.cwd, &env_file)
            .kind("vercel")?;
    }
    Ok(SyncReport {
        dry_run,
        git_branch: current.name.clone(),
        source: Source::Vercel,
        neon_branch: None,
        env_file,
        env_file_created: None,
        keys: Vec::new(),
        connection: None,
    })
}

/// `neon branches create`, retried like deletions while the project is
/// locked (right after a `db reset` deletion, Neon may still be busy).
fn create_with_retry(
    ctx: &mut Context<'_>,
    neon: &Neon<'_>,
    project: &str,
    name: &str,
    parent: &str,
    sleep: &Sleeper<'_>,
) -> Result<Option<NeonBranch>, Failure> {
    let mut delays = RETRY_DELAYS.iter();
    loop {
        match neon.create(project, name, parent) {
            Ok(branch) => return Ok(branch),
            Err(err) if is_locked_error(&err) => {
                let Some(&delay) = delays.next() else {
                    return Err(err)
                        .context("Neon project still locked after 5 attempts")
                        .kind("neon");
                };
                progress(
                    ctx,
                    &format!("Neon project locked, retrying in {}s…", delay.as_secs()),
                )?;
                sleep(delay);
            }
            Err(err) => return Err(err).kind("neon"),
        }
    }
}

/// Writes one progress line on stderr.
pub(super) fn progress(ctx: &mut Context<'_>, line: &str) -> Result<(), Failure> {
    writeln!(ctx.err, "{line}").kind("output")
}

/// The human summary on stdout.
///
/// # Errors
///
/// When writing fails.
pub fn write_human(report: &SyncReport, out: &mut dyn std::io::Write) -> anyhow::Result<()> {
    out.write_all(human_text(report).as_bytes())?;
    Ok(())
}

/// Text of [`write_human`].
#[must_use]
pub fn human_text(report: &SyncReport) -> String {
    let file = report.env_file.display();
    let mut text = String::new();
    let mut line = |s: String| {
        text.push_str(&s);
        text.push('\n');
    };
    if report.dry_run {
        line("Dry run: nothing was changed.".to_owned());
    }
    match (&report.source, &report.neon_branch) {
        (Source::Vercel, _) | (_, None) => {
            if report.dry_run {
                line(format!(
                    "Would run: vc env pull {file} --yes (on {})",
                    report.git_branch
                ));
            } else {
                line(format!("✓ {file} updated from Vercel"));
            }
        }
        (Source::Neon, Some(target)) => {
            if report.dry_run {
                line(match target.action {
                    BranchAction::Reuse => format!(
                        "Would reuse Neon branch {} ({})",
                        target.name,
                        target.id.as_deref().unwrap_or("?")
                    ),
                    BranchAction::Create => format!(
                        "Would create Neon branch {} from {}",
                        target.name,
                        target.parent.as_deref().unwrap_or("?")
                    ),
                });
                match report.env_file_created {
                    Some(Created::FromSeed) => line(format!("Would create {file} from .env")),
                    Some(Created::Empty) => line(format!("Would create {file} (empty)")),
                    None => {}
                }
                line(format!("Would set in {file}: {}", report.keys.join(", ")));
            } else {
                line(format!("✓ {file} updated with Neon branch credentials"));
                line(format!("  Branch: {}", target.name));
                if let Some(c) = &report.connection {
                    line(format!("  Pooled host: {}", c.pooled_host));
                    line(format!("  Direct host: {}", c.direct_host));
                    line(format!("  Database: {}", c.database));
                }
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIRECT: &str = "postgresql://neondb_owner:npg_secret@ep-cool-123.eu-central-1.aws.neon.tech/neondb?sslmode=require&channel_binding=require";
    const POOLED: &str = "postgresql://neondb_owner:npg_secret@ep-cool-123-pooler.eu-central-1.aws.neon.tech/neondb?sslmode=require&channel_binding=require";

    #[test]
    fn parses_neon_connection_strings() {
        let c = parse_connection(DIRECT).unwrap();
        assert_eq!(c.user, "neondb_owner");
        assert_eq!(c.password, "npg_secret");
        assert_eq!(c.host, "ep-cool-123.eu-central-1.aws.neon.tech");
        assert_eq!(c.database, "neondb");
    }

    #[test]
    fn decodes_percent_encoded_parts_and_keeps_the_port() {
        let c = parse_connection("postgres://us%40er:p%40ss%2Fw%24rd%3A@db.local:6543/my%20db")
            .unwrap();
        assert_eq!(c.user, "us@er");
        assert_eq!(c.password, "p@ss/w$rd:");
        assert_eq!(c.host, "db.local:6543");
        assert_eq!(c.database, "my db");
    }

    #[test]
    fn rejects_bad_urls_without_leaking_them() {
        for bad in [
            "mysql://u:secretpw@h/db",
            "postgres://u@h/db",
            "postgres://u:secretpw@h/",
            "not a url secretpw",
            "postgres://:secretpw@h/db",
        ] {
            let err = format!("{:#}", parse_connection(bad).unwrap_err());
            assert!(!err.contains("secretpw"), "{bad}: {err}");
        }
    }

    #[test]
    fn adds_sslmode_only_when_missing() {
        assert_eq!(with_sslmode(DIRECT).unwrap(), DIRECT);
        assert_eq!(
            with_sslmode("postgres://u:p@h/db").unwrap(),
            "postgres://u:p@h/db?sslmode=require"
        );
        assert_eq!(
            with_sslmode("postgres://u:p@h/db?channel_binding=require").unwrap(),
            "postgres://u:p@h/db?channel_binding=require&sslmode=require"
        );
    }

    #[test]
    fn maps_the_12_keys_like_the_script() {
        let direct = "postgres://u:p@direct.host/db";
        let values = env_values(POOLED, direct).unwrap().pairs;
        let get = |k: &str| values.iter().find(|(key, _)| *key == k).unwrap().1.clone();
        assert_eq!(values.len(), 12);
        assert_eq!(values.iter().map(|(k, _)| *k).collect::<Vec<_>>(), ENV_KEYS);
        for k in [
            "DATABASE_URL",
            "POSTGRES_URL",
            "POSTGRES_PRISMA_URL",
            "POSTGRES_DATABASE_URL",
        ] {
            assert_eq!(get(k), POOLED, "{k}");
        }
        assert_eq!(
            get("DIRECT_DATABASE_URL"),
            format!("{direct}?sslmode=require")
        );
        assert_eq!(get("POSTGRES_URL_NON_POOLING"), direct);
        assert_eq!(get("POSTGRES_DATABASE_URL_UNPOOLED"), direct);
        assert_eq!(get("POSTGRES_USER"), "u");
        assert_eq!(get("POSTGRES_PASSWORD"), "p");
        assert_eq!(
            get("POSTGRES_HOST"),
            "ep-cool-123-pooler.eu-central-1.aws.neon.tech"
        );
        assert_eq!(get("POSTGRES_PGHOST_UNPOOLED"), "direct.host");
        assert_eq!(get("POSTGRES_DATABASE"), "db");
    }
}
