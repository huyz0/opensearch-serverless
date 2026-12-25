//! The shard-state reports a data node sends the elected manager, as the
//! Java's `ShardStateAction` writes them: `internal:cluster/shard/started`
//! once a copy is open, `internal:cluster/shard/failure` with a named
//! reason when it could not be opened or was lost.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_stock_wire::cluster_shard::{FailedShardEntry, StartedShardEntry, actions, failure};
use oss_transport::client::{Call, Client, PeerId};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Output, TaskId};

use super::plan::Assigned;

/// The largest report written: a shard id, an allocation id and a reason.
const MAX_REPORT: usize = 64 * 1024;
/// How long a report may take before it is sent again with a later state.
const REPORT_TIMEOUT: Duration = Duration::from_secs(30);
/// The message of a failure to open a copy, the Java's words.
pub(crate) const OPEN_FAILED: &str = "failed to create shard";

/// Sends a report to a node.
pub(crate) trait Reporter: Send + Sync {
    /// Sends `body` as `action` to `to` and waits for its empty answer.
    ///
    /// # Errors
    ///
    /// The call failing, in words.
    fn send(&self, to: &DiscoveryNode, action: &'static str, body: &[u8]) -> Result<(), String>;
}

/// Reports sent over the member's transport client.
pub(crate) struct OverTransport(pub(crate) Arc<Client>);

impl Reporter for OverTransport {
    fn send(&self, to: &DiscoveryNode, action: &'static str, body: &[u8]) -> Result<(), String> {
        let port = u16::try_from(to.address.port).map_err(|e| e.to_string())?;
        let peer = PeerId {
            address: SocketAddr::new(to.address.ip, port),
            // ALLOC: one ephemeral id a report.
            ephemeral_id: Some(to.ephemeral_id.clone()),
            zone: None,
        };
        let now = Instant::now();
        let call = Call {
            action,
            headers: &[],
            compress: false,
            deadline: now.checked_add(REPORT_TIMEOUT).unwrap_or(now),
        };
        self.0
            .call(&peer, call, |out| out.bytes(body))
            .map(|_| ())
            .map_err(|e| format!("{e:?}"))
    }
}

/// `internal:cluster/shard/started`'s request for `assigned`.
///
/// # Errors
///
/// A field past the report's bound.
pub(crate) fn started(assigned: &Assigned) -> Result<Vec<u8>, String> {
    let entry = StartedShardEntry {
        parent: TaskId::EMPTY,
        shard: assigned.shard.clone(),
        allocation_id: assigned.copy.allocation_id.clone(),
        primary_term: assigned.copy.primary_term,
        // ALLOC: one message a report.
        message: format!("after {}", assigned.recovery),
    };
    encode(|out| entry.write(out))
}

/// `internal:cluster/shard/failure`'s request for `assigned`, failed for
/// `reason`: the copy is marked stale, as a Java node fails a copy it
/// removes.
///
/// # Errors
///
/// A field past the report's bound.
pub(crate) fn failed(assigned: &Assigned, reason: &str) -> Result<Vec<u8>, String> {
    let entry = FailedShardEntry {
        parent: TaskId::EMPTY,
        shard: assigned.shard.clone(),
        allocation_id: assigned.copy.allocation_id.clone(),
        primary_term: assigned.copy.primary_term,
        message: OPEN_FAILED.to_owned(),
        failure: Some(failure(reason)),
        mark_as_stale: true,
    };
    encode(|out| entry.write(out))
}

/// The action of each report.
pub(crate) const STARTED: &str = actions::STARTED;
/// The action of each failure.
pub(crate) const FAILURE: &str = actions::FAILURE;

fn encode(
    write: impl FnOnce(&mut Output<'_>) -> Result<(), oss_stock_wire::Error>,
) -> Result<Vec<u8>, String> {
    // ALLOC: one report, at most MAX_REPORT.
    let mut buf = Vec::new();
    write(&mut Output::new(&mut buf, MAX_REPORT)).map_err(|e| e.to_string())?;
    Ok(buf)
}
