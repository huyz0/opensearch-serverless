//! The crate's integration tests, one binary: the task queue, the
//! service that runs its batches, and the publication round.
// ARITH: test versions, times and counters stay far below their types' bounds.
#![allow(clippy::arithmetic_side_effects)]

/// What a round sends: each form written once.
mod bodies;
/// The followers checker: checks, failures, settings.
mod followers;
/// Join requests: validation by the joiner, holding, refusals.
mod intake;
/// Joins: validation, adding nodes, voting exclusions.
mod joins;
/// The lag detector: applied versions, checks, the bound.
mod lag;
/// The leader loop: joins, publications, the hand-over of the role.
mod leader;
/// The leader's metadata tasks and their acks.
mod leader_admin;
/// The leader's follower checks and lag detector.
mod leader_checks;
/// The leader's edges: room, failed writes, later terms, checks.
mod leader_edges;
/// The leader's mapping updates: merges, acknowledgements, refusals.
mod leader_mapping;
mod leader_mapping_waits;
/// The leader's batched reroutes and what a full queue holds.
mod leader_reroutes;
/// The leader's allocation rounds: joins, removals, reroutes.
mod leader_routing;
/// The leader's shard-started and shard-failed tasks.
mod leader_shards;
/// A leader over a failing store, answered as Java nodes would.
mod leader_sim;
/// The leader and terms: missing votes, late answers, pre-votes, later joins.
mod leader_terms;
/// A publication round: forms, commit, completion, failures.
mod publication;
/// The voting configuration: the Java examples, voters, exclusions.
mod reconfigure;
/// Nodes, a fake coordination state and helpers for publication rounds.
mod rounds;
/// The service: batches, version patching, publication outcomes, stepping down.
mod service;
/// A state to run tasks over.
mod support;
/// The queue: order, batching, time-outs, the bound, the listing.
mod tasks;
