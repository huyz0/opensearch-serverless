//! Stock OpenSearch's metadata services as pure executors over a cluster
//! state, so a Rust cluster manager changes the state as Java's would:
//! each takes the state the leader last committed and returns the next
//! one, or the Java exception it would throw. Versions are left to the
//! leader (`patchVersions`), and so is any reroute Java runs after.
//!
//! Ported from 3.10.0: `MetadataDeleteIndexService` (`delete`). The other
//! metadata services (create, settings, aliases, rollover) follow.

mod delete;
mod error;
mod java_hash;

pub use delete::{MAX_TOMBSTONES, delete_indices};
pub use error::{Cause, Failure, Kind};
