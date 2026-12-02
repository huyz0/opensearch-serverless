//! Route tests that read a process-wide switch at its default, each in a
//! binary where no node starts.
//!
//! A node's start sets process-wide switches to their configured values:
//! Painless native compile, and the active-shard bitmap of the schedule
//! registries. These tests check behaviour with each switch off, which is
//! what a process that never starts a node has. In the `server` binary a
//! node another test started turned them on, so the tests failed whenever
//! the binary ran as one process. nextest, which runs each test in its own
//! process, never saw it.

#[cfg(feature = "reader")]
#[path = "../support/mod.rs"]
mod support;

// Shared with the `server` binary's ISM tests, which use all of it.
#[cfg(all(feature = "reader", feature = "writer"))]
#[allow(dead_code)]
#[path = "../server/ism_rig.rs"]
mod ism_rig;

#[cfg(all(feature = "reader", feature = "writer"))]
mod ism_managed;

#[cfg(all(feature = "reader", feature = "writer"))]
mod pipeline_route;

#[cfg(feature = "reader")]
mod sql_routes;
