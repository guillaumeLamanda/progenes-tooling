//! System layer: subprocess execution and typed clients for external tools.
//!
//! Every external tool (`git`, later `gh`, `neonctl`, `vc`) is reached through
//! a [`exec::Runner`], so tests can swap the real processes for scripted ones.

pub mod exec;
pub mod git;
