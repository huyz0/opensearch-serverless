//! Publishing a shard's commit to the object store: one immutable blob per
//! segment, and a manifest in the shard's register, written only by
//! compare-and-swap so a replaced writer cannot be believed.
//!
//! Ported from `SegmentPublisher.publishCommit` (huyz0/OpenSearch
//! `feature/serverlessshell`) with its default settings: no staged
//! commits (see [`staging`]), no buckets, and node packs only when [`ShardPublisher::use_packs`] is given a
//! [`PackPlacement`] (default off).

mod adopt;
mod blob;
mod checkpoint;
mod claim;
mod commit_register;
mod error;
mod gate;
pub mod lazy;
mod names;
mod own_files;
mod packed;
mod publisher;
mod register;
pub mod staging;
mod unowned;
mod upload;

pub use commit_register::{CommitRegister, OwnRegister, RegisterValue};
pub use error::{CLAIM_MOVED, PublishError};
pub use gate::{CopyGate, GateCommit, GateVerdict};
pub use names::segment_name;
pub use packed::PackPlacement;
pub use publisher::{Published, ShardPublisher};
