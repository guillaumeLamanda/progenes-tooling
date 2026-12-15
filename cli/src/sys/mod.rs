//! System layer: subprocess execution and typed clients for external tools.
//!
//! Every external tool (`git`, `gh`, `neon`, `vc`) is reached through
//! a [`exec::Runner`], so tests can swap the real processes for scripted ones.

pub mod exec;
pub mod gh;
pub mod git;
pub mod neon;
pub mod vercel;

/// `serialize_with` helpers writing paths as (lossy) UTF-8 strings: serde's
/// own `Path` impl fails on non-UTF-8 paths, and JSON output must never fail.
pub(crate) mod serde_path {
    use std::path::{Path, PathBuf};

    use serde::Serializer;

    #[allow(clippy::ptr_arg)] // serde passes `&PathBuf`.
    pub(crate) fn lossy<S: Serializer>(path: &PathBuf, s: S) -> Result<S::Ok, S::Error> {
        lossy_path(path, s)
    }

    pub(crate) fn lossy_path<S: Serializer>(path: &Path, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&path.to_string_lossy())
    }

    #[allow(clippy::ref_option)] // serde passes `&Option<PathBuf>`.
    pub(crate) fn lossy_opt<S: Serializer>(
        path: &Option<PathBuf>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match path {
            Some(p) => s.serialize_some(&*p.to_string_lossy()),
            None => s.serialize_none(),
        }
    }
}
