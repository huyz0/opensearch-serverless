//! The repair of lost holders (docs/specs/ebs-repair) on a holder: a thread
//! of its own, a tick each refresh period, over the node's membership and
//! the state store; the grace (stock's
//! `cluster.routing.allocation.unassigned.node_left.delayed_timeout`)
//! followed from the cluster register. With `serverless.copies.repair` at
//! `hybrid`, a lost holder's shards are copied up on live holders before
//! its record is cleared (docs/specs/ebs-repair-walk), through gates of the
//! repair's own.

use std::sync::{Arc, OnceLock};

use oss_blob::BlobStore;
use oss_cluster::lease::{LeaseClock, Membership};
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;
use oss_types::settings::Live;

use crate::boot::BootError;
use crate::boot::config::NodeConfig;
use crate::boot::renew::Renewal;
use crate::copies_setting::{REPAIR, REPAIR_GIVE_UP_MILLIS, STORAGE_EBS_ENABLED};
use crate::copy_gate::Mode;
use crate::ebs_repair::{
    GateCopy, MembershipFleet, Repair, Seams, StoreRecords, Walk, WalkSettings,
};

/// Starts the repair and its copy-up of lines the start dropped, and
/// leaves it in `slot` for node stats.
///
/// # Errors
///
/// The repair's descriptor store cannot be built, or one of its threads
/// cannot start.
pub(in crate::boot) fn start(
    (config, registers): (&NodeConfig, &crate::meta_registers::MetaRegisters),
    (store, membership, clock): (&Arc<dyn BlobStore>, &Arc<Membership>, &Arc<dyn LeaseClock>),
    (client, auth, live): (&Arc<Client>, &Arc<Authenticator>, Arc<Live>),
    (slot, state): (&OnceLock<Arc<Repair>>, &Arc<dyn oss_blob::StateStore>),
) -> Result<[Renewal; 2], BootError> {
    let fleet = || MembershipFleet::new(Arc::clone(membership), Arc::clone(store), &config.base);
    let state = Arc::clone(state);
    let records = || StoreRecords::new(Arc::clone(&state) as _, &config.base);
    let now = {
        let clock = Arc::clone(clock);
        move || clock.now_millis()
    };
    let grace = {
        let live = Arc::clone(&live);
        move || {
            let millis = crate::copy_tuning::node_left_delayed_millis(&*live.current());
            i64::try_from(millis).unwrap_or(i64::MAX)
        }
    };
    let repair = Repair::new(
        &config.node_id,
        Seams {
            fleet: Box::new(fleet()),
            records: Box::new(records()),
            now: Box::new(now.clone()),
            grace: Box::new(grace),
        },
    );
    let parts = super::ebs_drain::parts(config, (registers, store), membership, (client, auth))
        .map_err(BootError::Cluster)?;
    // One descriptor read an index a walk (docs/specs/ebs-repair-walk AC-8).
    let (gates, commits) = (parts.gates, Arc::new(parts.commits.caching()));
    // A repair's gates ask this node as a holder of a shard on node disks:
    // it may hold the commit (docs/specs/ebs-accept, EA-v-e).
    gates.ask_self();
    // Each index's own count, from the descriptor a look read.
    let counts = Arc::clone(&commits);
    gates.set_index_copies(Box::new(move |_, uuid| counts.copies_of(uuid)));
    let regional = parts.regional;
    let follow = Arc::clone(&gates);
    let repair = Arc::new(repair.walking(Walk {
        fleet: Arc::new(fleet()),
        records: Arc::new(records()),
        copy: Arc::new(GateCopy {
            gates,
            commits,
            budget: parts.budget,
        }),
        // Reading the settings also has the repair's gates follow the
        // cluster's copy settings, at each tick and each walk.
        settings: Box::new(move || {
            let now = live.current();
            // The copy settings as the node follows them, enforced whatever
            // the publish gate's mode.
            let mut config = follow.config().followed(&*now);
            config.mode = Mode::Enforce;
            follow.set_config(config);
            follow.set_shape(crate::copy_gate::Shape::read(&*now));
            WalkSettings {
                // The walk counts the object store as a copy: only where it
                // keeps every commit.
                on: regional && REPAIR.get(&*now).unwrap_or_else(|_| REPAIR.default()) == "hybrid",
                ebs: STORAGE_EBS_ENABLED
                    .get(&*now)
                    .unwrap_or_else(|_| STORAGE_EBS_ENABLED.default()),
                give_up_millis: REPAIR_GIVE_UP_MILLIS
                    .get(&*now)
                    .unwrap_or_else(|_| REPAIR_GIVE_UP_MILLIS.default()),
                width: crate::copy_tuning::Tuning::read(&*now).outgoing,
            }
        }),
        now: Box::new(now),
    }));
    slot.set(Arc::clone(&repair)).ok();
    let relost = Arc::clone(&repair);
    let ticking = Renewal::spawn_named("ebs-repair", config.refresh_every(), move || repair.tick())
        .map_err(|e| BootError::Cluster(format!("the ebs repair thread: {e}")))?;
    // The copy-up of what this node's start dropped: a thread apart, so a
    // slow copy never stalls the tick.
    let relosting = Renewal::spawn_named("ebs-relost", config.refresh_every(), move || {
        relost.relost_tick()
    })
    .map_err(|e| BootError::Cluster(format!("the ebs relost thread: {e}")))?;
    Ok([ticking, relosting])
}
