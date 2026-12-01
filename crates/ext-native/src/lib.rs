//! Loading native plugin libraries ([ADR 0080](../../../docs/adr/0080-one-plugin-system-three-tiers.md),
//! section 1a): the trust decision comes first, then a private copy of
//! exactly the bytes that were judged, and only that copy is loaded.
//!
//! There is no Windows loader (docs/specs/plugin-system, "Not here"): the crate is empty there.
#![cfg(unix)]

pub mod bridge;
pub mod guard;
pub mod hostfns;
pub mod library;
pub mod private;
pub mod trust;
