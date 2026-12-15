//! Settings read from the environment (set by the consuming project's `mise.toml`).

use std::ffi::OsStr;
use std::path::PathBuf;

use anyhow::bail;

/// Project settings shared by the `worktree` and `db` commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// `NEON_PROJECT_ID`; `None` when unset or empty (Neon features disabled).
    pub neon_project_id: Option<String>,
    /// `NEON_PARENT_BRANCH`, default `main` (also when empty, like `${…:-main}`).
    pub neon_parent_branch: String,
    /// `DB_ENV_FILE`, default `.env.local` (also when empty).
    pub db_env_file: PathBuf,
    /// `DB_BRANCH_PREFIX`, default `preview/` only when **unset**: an empty
    /// value means no prefix (`${DB_BRANCH_PREFIX-preview/}` in bash).
    pub db_branch_prefix: String,
}

impl Default for Config {
    fn default() -> Self {
        Self::from_vars(std::iter::empty::<(&str, &str)>())
    }
}

impl Config {
    /// Reads the process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_vars(std::env::vars_os())
    }

    /// Reads `(name, value)` pairs; later pairs win. Non-UTF-8 values are
    /// converted lossily.
    #[must_use]
    pub fn from_vars<I, K, V>(vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        let mut project = None;
        let mut parent = None;
        let mut env_file = None;
        let mut prefix = None;
        for (key, value) in vars {
            let value = value.as_ref().to_string_lossy().into_owned();
            match key.as_ref().to_str() {
                Some("NEON_PROJECT_ID") => project = Some(value),
                Some("NEON_PARENT_BRANCH") => parent = Some(value),
                Some("DB_ENV_FILE") => env_file = Some(value),
                Some("DB_BRANCH_PREFIX") => prefix = Some(value),
                _ => {}
            }
        }
        let non_empty = |v: Option<String>| v.filter(|v| !v.is_empty());
        Self {
            neon_project_id: non_empty(project),
            neon_parent_branch: non_empty(parent).unwrap_or_else(|| "main".to_owned()),
            db_env_file: non_empty(env_file).map_or_else(|| ".env.local".into(), PathBuf::from),
            db_branch_prefix: prefix.unwrap_or_else(|| "preview/".to_owned()),
        }
    }

    /// The Neon project ID, or the bash scripts' error when it is missing.
    ///
    /// # Errors
    ///
    /// When `NEON_PROJECT_ID` is unset or empty.
    pub fn require_neon_project(&self) -> anyhow::Result<&str> {
        match &self.neon_project_id {
            Some(id) => Ok(id),
            None => bail!("NEON_PROJECT_ID not set in mise.toml"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_when_unset() {
        let c = Config::from_vars([("PATH", "/bin")]);
        assert_eq!(c.neon_project_id, None);
        assert_eq!(c.neon_parent_branch, "main");
        assert_eq!(c.db_env_file, PathBuf::from(".env.local"));
        assert_eq!(c.db_branch_prefix, "preview/");
        assert_eq!(c, Config::default());
        assert_eq!(
            c.require_neon_project().unwrap_err().to_string(),
            "NEON_PROJECT_ID not set in mise.toml"
        );
    }

    #[test]
    fn reads_values() {
        let c = Config::from_vars([
            ("NEON_PROJECT_ID", "proj-1"),
            ("NEON_PARENT_BRANCH", "dev"),
            ("DB_ENV_FILE", ".env"),
            ("DB_BRANCH_PREFIX", "pr/"),
        ]);
        assert_eq!(c.require_neon_project().unwrap(), "proj-1");
        assert_eq!(c.neon_parent_branch, "dev");
        assert_eq!(c.db_env_file, PathBuf::from(".env"));
        assert_eq!(c.db_branch_prefix, "pr/");
    }

    #[test]
    fn empty_prefix_is_kept_but_other_empty_values_fall_back() {
        let c = Config::from_vars([
            ("NEON_PROJECT_ID", ""),
            ("NEON_PARENT_BRANCH", ""),
            ("DB_ENV_FILE", ""),
            ("DB_BRANCH_PREFIX", ""),
        ]);
        assert_eq!(c.neon_project_id, None);
        assert_eq!(c.neon_parent_branch, "main");
        assert_eq!(c.db_env_file, PathBuf::from(".env.local"));
        assert_eq!(c.db_branch_prefix, "");
    }
}
