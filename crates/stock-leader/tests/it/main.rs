//! The crate's integration tests, one binary: the task queue and the
//! service that runs its batches.
// ARITH: test versions, times and counters stay far below their types' bounds.
#![allow(clippy::arithmetic_side_effects)]

/// The service: batches, version patching, publication outcomes, stepping down.
mod service;
/// A state to run tasks over.
mod support;
/// The queue: order, batching, time-outs, the bound, the listing.
mod tasks;
