//! The proactive take of a dead node's shards, the one lease read it
//! decides, and the pass collecting dead nodes' logs (with the own quorum
//! log's and the inherited S3 log epochs' coverage).

use std::sync::Arc;
use std::time::Duration;

use oss_cluster::lease::{LeaseClock, Membership};
use oss_writer::log::{LeaseKeeper, NodeLogCommitter};
use oss_writer::takeover::Predecessors;

use super::NodeConfig;
use crate::writer::dead_log_pass::{InheritedCover, InheritedParts};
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

/// The lease keeper and the S3 log committer it writes the lease from,
/// for the inherited epochs' coverage.
pub(super) struct Covered(Arc<LeaseKeeper>, Arc<NodeLogCommitter>);

impl Covered {
    /// The keeper and committer, shared.
    pub(super) fn of(keeper: &Arc<LeaseKeeper>, committer: &Arc<NodeLogCommitter>) -> Self {
        Self(Arc::clone(keeper), Arc::clone(committer))
    }
}

/// What the pass covers of this node's own logs.
pub(super) struct Covers {
    own: Option<OwnCover>,
    inherited: Option<(Arc<WriterRole>, Covered, String)>,
}

/// The pass collecting dead nodes' logs over `parts`, judging time by
/// `clock`, covering the node's own logs as `covers` says.
pub(super) fn collecting(
    parts: DeadLogParts,
    clock: &Arc<dyn LeaseClock>,
    covers: Covers,
) -> DeadLogPass {
    let inherited = covers
        .inherited
        .map(|(role, Covered(keeper, committer), ephemeral)| {
            InheritedCover::new(InheritedParts {
                role,
                keeper,
                committer,
                membership: Arc::clone(&parts.membership),
                node_id: parts.node_id.clone(),
                ephemeral,
                term: parts.term,
            })
        });
    let clock = Arc::clone(clock);
    let mut pass = DeadLogPass::new(parts, Box::new(move || clock.now_millis()));
    if let Some(own) = covers.own {
        pass = pass.with_own(own);
    }
    if let Some(inherited) = inherited {
        pass = pass.with_inherited(inherited);
    }
    pass
}

/// The coverage of this node's own logs: its quorum log
/// (docs/specs/ebs-quorum-upkeep U3) on a node that writes one, and the S3
/// log epochs its lease inherited (docs/specs/node-inherited-epochs) on a
/// node whose committer writes the lease, which a quorum log committer
/// never does.
pub(super) fn covers(
    config: &NodeConfig,
    (role, predecessors): (Arc<WriterRole>, Arc<Predecessors>),
    covered: Covered,
    ephemeral: &str,
) -> Covers {
    let inherited = (!covered.1.is_quorum())
        // ALLOC: one id, once a node.
        .then(|| (Arc::clone(&role), covered, ephemeral.to_owned()));
    let own = role
        .quorum_log_stats()
        .map(|_| OwnCover::new(Arc::clone(&role), predecessors, &config.node_id, ephemeral));
    Covers { own, inherited }
}
