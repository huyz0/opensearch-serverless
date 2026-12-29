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

use super::plan::{Assigned, Failure};

/// The largest report written: a shard id, an allocation id and a reason.
const MAX_REPORT: usize = 64 * 1024;
/// How long a report may take; it is sent again with the next state, or
/// on the data plane's retry.
const REPORT_TIMEOUT: Duration = Duration::from_secs(10);

/// Sends a report to a node.
pub(crate) trait Reporter: Send + Sync {
    /// Sends `body` as `action` to `to` and waits for its empty answer,
    /// or until `give_up` says so.
    ///
    /// # Errors
    ///
    /// The call failing, in words.
    fn send(
        &self,
        to: &DiscoveryNode,
        action: &'static str,
        body: &[u8],
        give_up: &dyn Fn() -> bool,
    ) -> Result<(), String>;
}

/// Reports sent over the member's transport client.
pub(crate) struct OverTransport(pub(crate) Arc<Client>);

impl Reporter for OverTransport {
    fn send(
        &self,
        to: &DiscoveryNode,
        action: &'static str,
        body: &[u8],
        give_up: &dyn Fn() -> bool,
    ) -> Result<(), String> {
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
            .call_until(&peer, call, give_up, |out| out.bytes(body))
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
        // ALLOC: the shard id, a report.
        shard: assigned.shard.clone(),
        // ALLOC: the allocation id, a report.
        allocation_id: assigned.copy.allocation_id.clone(),
        primary_term: assigned.copy.primary_term,
        // ALLOC: one message a report.
        message: format!("after {}", assigned.recovery),
    };
    encode(|out| entry.write(out))
}

/// `internal:cluster/shard/failure`'s request for `assigned`, failed with
/// `why`: as the Java's `localShardFailed`, the copy is marked stale and
/// the primary term is 0, which the manager reads as a copy failing itself
/// rather than a primary failing a replica.
///
/// # Errors
///
/// A field past the report's bound.
pub(crate) fn failed(assigned: &Assigned, why: &Failure) -> Result<Vec<u8>, String> {
    let entry = FailedShardEntry {
        parent: TaskId::EMPTY,
        // ALLOC: the shard id, a report.
        shard: assigned.shard.clone(),
        // ALLOC: the allocation id, a report.
        allocation_id: assigned.copy.allocation_id.clone(),
        primary_term: 0,
        // ALLOC: the message, a report.
        message: why.message.clone().into_owned(),
        failure: why.reason.as_deref().map(failure),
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
