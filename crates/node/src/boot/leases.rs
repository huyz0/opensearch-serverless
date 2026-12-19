//! The node's membership, and the write-log epochs an earlier process of
//! this node left in its lease, both in the home the node's registers keep
//! leases in.
//!
//! With leases on the state group the membership is built before the
//! group can answer (it makes no request), and the epochs are read only
//! once this node's replica runs: a lone voter's group has no leader
//! before. The read is retried to a deadline and the start refused past
//! it, never begun with no epochs, which would write over an earlier
//! process's log.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::BlobStore;
use oss_cluster::{ClusterError, LeaseClock, LeaseConfig, Membership};
use oss_format::{NodeLease, NodeLogEpoch};

use super::support::{cluster, earlier_epochs};
use super::{BootError, NodeConfig};
use crate::meta_registers::MetaRegisters;

/// The pause between two reads of the epochs while the group elects.
const RETRY_PAUSE: Duration = Duration::from_millis(200);

/// The membership over the deployment's leases, a fleet of at most
/// `max_members`, in the home `registers` keep them in. Makes no request.
pub(super) fn membership(
    (config, registers): (&NodeConfig, &MetaRegisters),
    store: &Arc<dyn BlobStore>,
    clock: &Arc<dyn LeaseClock>,
    max_members: usize,
) -> Result<Arc<Membership>, BootError> {
    let lease = LeaseConfig {
        ttl_millis: config.lease_ttl_millis,
        max_members,
        conditional_deletes: false,
    };
    let made = registers
        .membership(Arc::clone(store), &config.base, Arc::clone(clock), lease)
        .map_err(cluster)?;
    made.set_takeover_probe(config.early_revoke);
    // ALLOC: one membership, once a node.
    Ok(Arc::new(made))
}

/// The epochs this node's lease names now, read where `membership` keeps
/// leases: once when `patience` is zero, else again after each failure
/// until `patience` has passed.
///
/// # Errors
///
/// The last failure, once `patience` has passed.
pub(super) fn epochs(
    config: &NodeConfig,
    membership: &Membership,
    patience: Duration,
) -> Result<Vec<NodeLogEpoch>, BootError> {
    let deadline = Instant::now().checked_add(patience);
    loop {
        match earlier_epochs(membership.state().as_ref(), &config.base, &config.node_id) {
            Ok(epochs) => return Ok(epochs),
            Err(e) if deadline.is_some_and(|d| Instant::now() < d) => {
                oss_obs::warn!(
                    "the node's lease is not readable yet, retrying",
                    why = &e.to_string()
                );
                std::thread::sleep(RETRY_PAUSE);
            }
            Err(e) => {
                return Err(BootError::Cluster(format!(
                    "this node's lease could not be read within {} ms, so the write-log \
                     epochs an earlier process left are unknown: {e}",
                    patience.as_millis()
                )));
            }
        }
    }
}

/// Enrols `lease`: once when `patience` is zero, else again after each
/// failure of the store (a group electing) until `patience` has passed. A
/// duplicate or a revocation is not retried.
///
/// # Errors
///
/// As [`Membership::renew`].
pub(super) fn enrol(
    membership: &Membership,
    lease: &NodeLease,
    patience: Duration,
) -> Result<(), BootError> {
    let deadline = Instant::now().checked_add(patience);
    loop {
        match membership.renew(lease) {
            Ok(_) => return Ok(()),
            Err(ClusterError::Blob(e)) if deadline.is_some_and(|d| Instant::now() < d) => {
                oss_obs::warn!("the node's enrolment is retried", why = &e.to_string());
                std::thread::sleep(RETRY_PAUSE);
            }
            Err(e) => return Err(cluster(e)),
        }
    }
}

/// Refuses to start a state replica with a fresh disk when another live
/// process holds this node's lease at another address: two replicas under
/// one voter id could vote twice in a term. Only an answer refuses: a
/// group that cannot answer (a cluster forming, every voter fresh) lets
/// the start go on, as enrolment still refuses a duplicate.
///
/// # Errors
///
/// [`BootError::Cluster`] naming the other process.
pub(super) fn refuse_duplicate(
    membership: &Membership,
    node_id: &str,
    advertise: &str,
) -> Result<(), BootError> {
    match membership.live_duplicate(node_id, advertise) {
        Ok(None) => Ok(()),
        Ok(Some(other)) => Err(BootError::Cluster(format!(
            "another live process ({} at {}) holds this node's lease: a state voter \
             with a fresh disk must not run beside it",
            other.ephemeral_id, other.address
        ))),
        Err(e) => {
            oss_obs::warn!(
                "the node's lease could not be read before its replica starts",
                why = &e.to_string()
            );
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "leases_tests.rs"]
mod tests;
