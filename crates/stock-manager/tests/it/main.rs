//! The crate's integration tests, one binary: the Java's own rule tests
//! ported, a seeded safety simulation, and the messages against bytes
//! 3.10.0 wrote.
// ARITH: test terms, versions and counters stay far below their types' bounds.
#![allow(clippy::arithmetic_side_effects)]

/// Who a Rust manager may hand the role to, and the caretaker's hand-over.
mod abdication;
/// The caretaker: stand, publish, hand on, against Java-shaped voters.
mod caretaker;
/// A Java node taken in after the caretaker found no one to hand to.
mod caretaker_admit;
/// The caretaker's edges: newer terms, late answers, following.
mod caretaker_edges;
/// The caretaker under lost messages, down nodes and checks.
mod caretaker_faults;
/// A bus of one caretaker and Java-shaped voters.
mod caretaker_sim;
/// The persisted state on disk: restarts, incremental writes, damage.
mod disk;
/// The disk state under damage, limits and failing writes.
mod disk_faults;
/// Failed writes and other edges the Java tests miss.
mod edges;
/// Pre-voting: the answer and the round.
mod prevote;
/// Publish requests, publish responses and commits.
mod publish;
/// Seeded runs of several nodes checking one manager and one state per term and version.
mod safety;
/// `CoordinationState`'s rules, one case at a time.
mod state;
/// Nodes, states and a seeded generator shared by the tests.
mod support;
/// The messages against the bytes 3.10.0 wrote.
mod wire;
