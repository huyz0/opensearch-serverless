//! oss-state's integration tests, built as one test binary (ADR 0070): each file is
//! a module, and every test still runs as its own process under nextest. One
//! binary links once, where 27 linked 27 times.

mod backup;
#[cfg(feature = "sim")]
mod conformance;
#[cfg(feature = "sim")]
mod fsdisk;
#[cfg(feature = "sim")]
mod host;
#[cfg(feature = "sim")]
mod host_background;
#[cfg(feature = "sim")]
mod host_log_bytes;
#[cfg(feature = "sim")]
mod host_split;
#[cfg(feature = "sim")]
mod lin;
#[cfg(feature = "sim")]
mod members;
mod members_edges;
#[cfg(feature = "sim")]
mod quiesce;
#[cfg(feature = "sim")]
mod quiet_hint;
#[cfg(feature = "sim")]
mod quiet_stall;
#[cfg(feature = "sim")]
mod range;
#[cfg(feature = "sim")]
mod range_edges;
#[cfg(feature = "sim")]
mod ranges;
mod ranges_errors;
mod ranges_splits;
mod ranges_values;
mod ranges_watch;
#[cfg(feature = "sim")]
mod sim;
#[cfg(feature = "sim")]
mod snapfile;
#[cfg(feature = "sim")]
mod snapshot;
mod snapshot_cost;
mod split_point;
#[cfg(feature = "sim")]
mod wal;
#[cfg(feature = "sim")]
mod wire;
