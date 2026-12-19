//! The state role's replicated register store ([ADR 0902]): one Raft
//! group as a sans-IO state machine over per-key linearizable registers,
//! with the deterministic simulation and linearizability checker that
//! hold it to account (feature `sim`).
//!
//! [ADR 0902]: ../../../docs/adr/0902-the-state-role-is-a-raft-group-of-registers.md

pub mod backup;
pub mod command;
pub mod disk;
pub mod fsdisk;
pub mod host;
pub mod kv;
pub mod members;
mod opcodec;
pub mod raft;
pub mod range;
pub mod ranges;
#[cfg(any(test, feature = "sim"))]
pub mod sim;
pub mod snapshot;
pub mod store;
pub mod wal;
pub mod wire;

pub use command::{Change, MAX_VALUES_PAGE_BYTES, MAX_WATCH_HOLD_MS, NodeId, Op, Query, Reply};
pub use kv::Kv;
pub use raft::{Action, Bug, Config, Entry, HardState, Input, Msg, Persist, Raft, Role, SnapWrite};
