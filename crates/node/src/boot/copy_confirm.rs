//! EBS mode's copy confirmations on the holder (docs/specs/ebs-copy-confirm):
//! behind `OSS_EBS_COPY_CONFIRM`, off by default. Off, the action answers
//! `Off` and runs nothing. On, it runs on a transport lane of its own, and
//! once the node holds its lease answers with a holder over the reader's
//! local copies and this node's holdings record, claimed for this process.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_blob::state::BlobState;
use std::time::Duration;

use oss_cluster::holdings::{Holdings, HoldingsError, Reconciled};
use oss_cluster::lease::{LeaseClock, Membership};
use oss_transport::actions::copy_confirm::COPY_CONFIRM_ACTION;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;
use oss_transport::server::{Lane, ServerConfig};

use super::BootError;
use super::config::NodeConfig;
use crate::boot::transport::{Late, Slot};
use crate::copy_confirm::{ConfirmHandler, GroupRecord, Holder, HolderState};
use crate::lifecycle::Readiness;
use crate::local_copy::ConfirmLane;

mod ebs_drain;
mod ebs_repair;
mod peer_reads;

/// The lane, when the switch is on.
fn lane(config: &NodeConfig) -> Option<ConfirmLane> {
    config.local_copy.as_ref().and_then(|c| c.confirm)
}

/// Registers the action: answering `Off` with the switch off, else a slot
/// [`wire`] fills.
pub(super) fn register(
    registry: &mut crate::handlers::Registry,
    config: &NodeConfig,
) -> Result<Option<Arc<Slot>>, BootError> {
    let cluster = |e: crate::handlers::Duplicate| BootError::Cluster(e.to_string());
    if lane(config).is_none() {
        registry
            .add(COPY_CONFIRM_ACTION, ConfirmHandler::new(None))
            .map_err(cluster)?;
        return Ok(None);
    }
    let late = Late::default();
    let slot = late.slot();
    registry.add(COPY_CONFIRM_ACTION, late).map_err(cluster)?;
    Ok(Some(slot))
}

/// `transport` with the confirmations' lane, when the switch is on.
pub(super) fn with_lane(config: &NodeConfig, mut transport: ServerConfig) -> ServerConfig {
    if let Some(lane) = lane(config) {
        transport.lanes.push(Lane {
            // ALLOC: one action name, once a node.
            actions: vec![COPY_CONFIRM_ACTION.to_owned()],
            workers: lane.workers,
            queue: lane.queue,
        });
    }
    transport
}

/// What a holder asks of this node: whether it drains, and whether its
/// lease is self-valid by its own clock.
struct NodeState {
    membership: Arc<Membership>,
    readiness: Arc<Readiness>,
    clock: Arc<dyn LeaseClock>,
}

impl HolderState for NodeState {
    fn draining(&self) -> bool {
        self.readiness.state() == "draining"
    }

    fn self_valid(&self) -> bool {
        // Holds a lease, and it is still valid by this node's clock.
        self.membership.own_expires_at_millis() != 0
            && self.membership.self_valid_at(self.clock.now_millis())
    }
}

/// What [`wire`] reaches the node's state through: its membership,
/// readiness, clock, the transport client and signer, and the cluster
/// register as the node follows it.
type At<'a> = (
    &'a Arc<Membership>,
    &'a Arc<Readiness>,
    &'a Arc<dyn LeaseClock>,
    (
        &'a Arc<Client>,
        &'a Arc<Authenticator>,
        Arc<oss_types::settings::Live>,
    ),
);

/// Fills `slot` with a holder over `search`'s local copies and this node's
/// holdings record in `store`, claimed for `ephemeral`, and starts the
/// repair of lost holders (docs/specs/ebs-repair); nothing with the switch
/// off.
///
/// # Errors
///
/// The record cannot be claimed, or a thread cannot start.
pub(super) fn wire(
    slot: Option<&Arc<Slot>>,
    assembled: &crate::assemble::Assembled,
    (config, ephemeral, store): (&NodeConfig, &str, &Arc<dyn BlobStore>),
    (membership, readiness, clock, (client, auth, live)): At<'_>,
) -> Result<Option<super::renew::Renewal>, BootError> {
    peer_reads::install(
        assembled,
        config,
        (membership, clock),
        (client, auth, Arc::clone(&live)),
    );
    let Some(slot) = slot else {
        return Ok(None);
    };
    let shared = (store, membership, clock);
    let repairing = ebs_repair::start(config, shared, Arc::clone(&live), &assembled.repair)?;
    holder(
        slot,
        assembled,
        (config, ephemeral, store),
        (membership, readiness, clock, (client, auth, live)),
    )?;
    Ok(Some(repairing))
}

/// The holder [`wire`] fills `slot` with.
fn holder(
    slot: &Arc<Slot>,
    assembled: &crate::assemble::Assembled,
    (config, ephemeral, store): (&NodeConfig, &str, &Arc<dyn BlobStore>),
    (membership, readiness, clock, (client, auth, live)): At<'_>,
) -> Result<(), BootError> {
    let Some(copies) = assembled.search.local_copies() else {
        // The holder switch is the cluster's: a node that keeps no copies
        // (it serves no reads) holds nothing and answers `Off`.
        eprintln!(
            "serverless.copies.holder.enabled is on, but this node keeps no local copies: it confirms nothing"
        );
        slot.set(Arc::new(ConfirmHandler::new(None))).ok();
        return Ok(());
    };
    // One owner register write a process start.
    let holdings = Holdings::claim(
        Arc::new(BlobState::new(Arc::clone(store))),
        &config.base,
        &config.node_id,
        ephemeral,
    )
    .map_err(|e| BootError::Cluster(format!("the holdings record: {e}")))?;
    let state = NodeState {
        membership: Arc::clone(membership),
        readiness: Arc::clone(readiness),
        clock: Arc::clone(clock),
    };
    // What the node's drain reads of this holder's confirmations.
    let activity: Arc<crate::copy_confirm::Activity> = Arc::default();
    let parts =
        ebs_drain::parts(config, store, membership, (client, auth)).map_err(BootError::Cluster)?;
    // A drain asked before the record is reconciled answers `starting`,
    // and starts once the evacuation is built.
    let drain = ebs_drain::NodeDrain::new();
    if !readiness.set_evacuation(Arc::clone(&drain) as Arc<dyn crate::lifecycle::Evacuate>) {
        return Err(BootError::Cluster(
            "the node's drain was set twice".to_owned(),
        ));
    }
    let (slot, copies) = (Arc::clone(slot), Arc::clone(copies));
    // Off the boot path: the record is reconciled, then the holder answers;
    // until then the action is refused as starting, and the node renews its
    // lease meanwhile.
    std::thread::Builder::new()
        .name("holdings-reconcile".to_owned())
        .spawn(move || {
            let Some(holdings) = reconciled(
                holdings,
                &copies
                    .held_shards()
                    .into_iter()
                    .map(|(shard, _)| shard)
                    // ALLOC: one name a held shard, once at start.
                    .collect::<Vec<_>>(),
            ) else {
                drain.not_owner();
                return;
            };
            let holdings = Arc::new(holdings);
            let holder = Holder::new(
                Arc::clone(&copies) as Arc<dyn crate::copy_confirm::CopyFiles>,
                Arc::new(GroupRecord::new(Arc::clone(&holdings))),
                Arc::new(state),
                Arc::clone(&activity),
            );
            slot.set(Arc::new(ConfirmHandler::new(Some(Arc::new(holder)))))
                .ok();
            ebs_drain::install(&drain, parts, copies, activity, holdings, live);
        })
        .map_err(|e| BootError::Cluster(format!("the holdings reconcile thread: {e}")))?;
    Ok(())
}

/// How long the reconcile waits before trying again, at first and at most.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MOST: Duration = Duration::from_secs(60);

/// `holdings` once its record names exactly `held` (the shards the replayed
/// pins hold): one read a chunk, a write a chunk changed or inherited from
/// the previous process. A failure is tried again, backing off, since
/// chunks already read are not read again; `None` once another process
/// owns the record, when this one never confirms.
fn reconciled(mut holdings: Holdings, held: &[String]) -> Option<Holdings> {
    // ALLOC: one borrowed name a held shard, once at start.
    let names: Vec<&str> = held.iter().map(String::as_str).collect();
    let mut wait = RETRY_FIRST;
    loop {
        match holdings.reconcile(&names) {
            Ok(done) => {
                if done != Reconciled::default() {
                    eprintln!("holdings record reconciled: {done:?}");
                }
                return Some(holdings);
            }
            Err(HoldingsError::Fenced) => {
                eprintln!("holdings record: another process owns it; this one confirms nothing");
                return None;
            }
            Err(e) => {
                eprintln!("holdings record: reconcile failed, trying again in {wait:?}: {e}");
                std::thread::sleep(wait);
                wait = wait.saturating_mul(2).min(RETRY_MOST);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddr};

    fn config(confirm: &str) -> NodeConfig {
        let lookup = |key: &str| match key {
            "OSS_NODE_ID" => Some("n1".to_owned()),
            "OSS_STORE" => Some("fs".to_owned()),
            "OSS_FS_ROOT" => Some("/unused".to_owned()),
            "OSS_LOCAL_COPY_DIR" => Some("/unused-copies".to_owned()),
            "OSS_LOCAL_COPY_BYTES" => Some("1048576".to_owned()),
            "OSS_EBS_COPY_CONFIRM" => Some(confirm.to_owned()),
            "OSS_EBS_COPY_CONFIRM_WORKERS" => Some("3".to_owned()),
            "OSS_EBS_COPY_CONFIRM_QUEUE" => Some("7".to_owned()),
            _ => None,
        };
        NodeConfig::from_lookup(lookup).expect("valid")
    }

    fn transport() -> ServerConfig {
        let at = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        ServerConfig::new(crate::boot::transport::describe("n1", "e", at), "c", 4)
    }

    // docs/specs/ebs-copy-confirm AC-23
    #[test]
    fn the_lane_is_added_only_with_the_switch_on() {
        assert!(with_lane(&config("false"), transport()).lanes.is_empty());
        assert_eq!(
            with_lane(&config("true"), transport()).lanes,
            vec![Lane {
                actions: vec![COPY_CONFIRM_ACTION.to_owned()],
                workers: 3,
                queue: 7,
            }]
        );
    }
}
