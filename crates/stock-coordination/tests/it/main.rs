//! The crate's integration tests, one binary: the codecs against
//! Java-written bytes, the follower's handlers one request at a time, the
//! host contract, and the seeded simulation.

/// What the follower promises its host.
mod contract;
/// Edges of the follower's rules.
mod edges;
/// The follower's handlers driven directly.
mod follower;
/// The seeded simulation against scripted Java-like managers.
mod sim;
/// The term lent to a standing machine and given back.
mod standing;
/// A voter's durable writes, halting, restoring and pre-vote answers.
mod voter;
/// Every message against the bytes 3.10.0 wrote.
mod wire;
