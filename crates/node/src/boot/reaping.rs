//! The proactive take of a dead node's shards, the one lease read it
//! decides, and the pass collecting dead nodes' logs (with the own quorum
//! log's coverage).

use std::sync::Arc;
use std::time::Duration;

use oss_cluster::lease::{LeaseClock, Membership};
use oss_writer::takeover::Predecessors;

use super::NodeConfig;
use crate::writer::{
    DeadLogParts, DeadLogPass, OwnCover, ProactiveConfig, ProactiveTakeover, WriterRole,
};

/// The proactive take of a dead node's shards, off unless the setting is on.
/// A pass runs on a thread of its own, so a slow take never delays a lease;
/// it reads each dead log through the opener's `predecessors`, so a log is
/// fenced once however a shard is taken.
pub(super) fn takeover(
    config: &NodeConfig,
    membership: &Membership,
    role: Arc<WriterRole>,
    predecessors: &Arc<Predecessors>,
) -> Arc<ProactiveTakeover> {
    let proactive = Arc::new(ProactiveTakeover::new(
        &config.node_id,
        ProactiveConfig {
            enabled: config.proactive_takeover && config.takes_writes(),
            reapers: config.proactive_reapers,
            max_concurrent: config.proactive_max_concurrent,
            pass: Duration::from_millis(config.proactive_pass_millis),
            rust_reapers_only: config.proactive_rust_reapers_only,
            stagger_millis: i64::try_from(config.renew_every().as_millis()).unwrap_or(i64::MAX),
        },
        role,
        Arc::clone(predecessors),
    ));
    if config.dead_lease_backoff {
        let reaper = Arc::clone(&proactive);
        membership.set_dead_read_policy(Some(Arc::new(move |dead, live| {
            reaper.may_reap(dead, live)
        })));
    }
    proactive
}

/// The pass collecting dead nodes' logs over `parts`, judging time by
/// `clock`, covering the node's own quorum log through `own` when given.
pub(super) fn collecting(
    parts: DeadLogParts,
    clock: &Arc<dyn LeaseClock>,
    own: Option<OwnCover>,
) -> DeadLogPass {
    let clock = Arc::clone(clock);
    let pass = DeadLogPass::new(parts, Box::new(move || clock.now_millis()));
    match own {
        Some(own) => pass.with_own(own),
        None => pass,
    }
}

/// The coverage of this node's own quorum log (docs/specs/ebs-quorum-upkeep
/// U3), on a node that writes one.
pub(super) fn own_cover(
    config: &NodeConfig,
    role: Arc<WriterRole>,
    predecessors: Arc<Predecessors>,
    ephemeral: &str,
) -> Option<OwnCover> {
    role.quorum_log_stats()?;
    Some(OwnCover::new(
        role,
        predecessors,
        &config.node_id,
        ephemeral,
    ))
}
