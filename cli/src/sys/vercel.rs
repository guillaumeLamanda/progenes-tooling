//! Typed `vc` (Vercel CLI) client over a [`Runner`].

use std::path::Path;

use anyhow::Context as _;

use super::exec::{Cmd, Runner};

/// `vc` client.
#[derive(Clone)]
pub struct Vercel<'a> {
    runner: &'a dyn Runner,
}

impl std::fmt::Debug for Vercel<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vercel").finish_non_exhaustive()
    }
}

impl<'a> Vercel<'a> {
    pub fn new(runner: &'a dyn Runner) -> Self {
        Self { runner }
    }

    /// `vc env pull <file> --yes`, run in `cwd` (the linked project directory).
    ///
    /// # Errors
    ///
    /// When `vc` cannot run or fails; the message hints at `vc login` and the
    /// error chain keeps `vc`'s stderr.
    pub fn env_pull(&self, cwd: &Path, file: &Path) -> anyhow::Result<()> {
        let cmd = Cmd::new("vc")
            .args(["env", "pull"])
            .arg(file)
            .arg("--yes")
            .current_dir(cwd);
        self.runner
            .run(&cmd)
            .and_then(|out| out.check(&cmd))
            .with_context(|| {
                format!(
                    "failed to pull environment variables from Vercel into {}; \
                     are you authenticated? Run: vc login",
                    file.display()
                )
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::exec::{CommandError, FakeRunner, Output};

    #[test]
    fn env_pull_argv_and_cwd() {
        let fake = FakeRunner::new();
        fake.on(["vc", "env", "pull", ".env.local", "--yes"], Output::ok(""));
        Vercel::new(&fake)
            .env_pull(Path::new("/work/app"), Path::new(".env.local"))
            .unwrap();
        assert_eq!(
            fake.calls()[0].get_current_dir(),
            Some(Path::new("/work/app"))
        );
        fake.assert_no_unexpected();
    }

    #[test]
    fn env_pull_error_hints_login_and_keeps_stderr() {
        let fake = FakeRunner::new();
        fake.on_prefix(
            ["vc", "env", "pull"],
            Output::failure(1, "Error: No existing credentials found.\n"),
        );
        let err = Vercel::new(&fake)
            .env_pull(Path::new("/w"), Path::new("/w/.env.local"))
            .unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("Run: vc login"), "{text}");
        assert!(text.contains("/w/.env.local"), "{text}");
        assert!(text.contains("No existing credentials found."), "{text}");
        assert!(err.downcast_ref::<CommandError>().is_some());

        // Not installed.
        let fake = FakeRunner::new();
        fake.on_spawn_error(["vc", "env", "pull", "f", "--yes"], "not found");
        let err = Vercel::new(&fake)
            .env_pull(Path::new("/w"), Path::new("f"))
            .unwrap_err();
        assert!(format!("{err:#}").contains("not found"));
    }
}
