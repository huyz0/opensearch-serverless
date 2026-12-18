//! Deterministic simulation of a Raft group: a virtual clock, a seeded
//! generator, a faulty network, disks that lose what was not synced, and
//! clients whose histories a checker holds to linearizability.
//!
//! One seed makes one run, bit for bit. Everything the group can feel from
//! outside is here: lost, duplicated, delayed and reordered messages,
//! partitions (whole and one-way), crashes that keep a random prefix of
//! unsynced writes, restarts, and replicas ticking at different rates.

mod checks;
mod cluster;
mod config;
mod disk;
pub mod lin;
mod members;
mod quiet;
pub mod rng;
mod snaps;
mod store;
mod workload;

pub use cluster::{Req, Sim};
pub use config::{SimConfig, SnapBug};
pub use disk::SimDisk;
pub use store::SimStore;
pub use workload::Chaos;
