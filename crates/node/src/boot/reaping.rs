//! The proactive take of a dead node's shards, and the one lease read it
//! decides.

use std::sync::Arc;
use std::time::Duration;

use oss_cluster::lease::Membership;
use oss_writer::takeover::Predecessors;

use super::NodeConfig;
use crate::writer::{ProactiveConfig, ProactiveTakeover, WriterRole};

/// The proactive take of a dead node's shards, off unless the setting is on.
/// A pass runs on a thread of its own, so a slow take never delays a lease;
/// it reads each dead log through the opener's `predecessors`, so a log is
/// fenced once however a shard is taken.
pub(super) fn takeover(
    config: &NodeConfig,
    membership: &Membership,
    role: Arc<WriterRole>,
    predecessors: Arc<Predecessors>,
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
        predecessors,
    ));
    if config.dead_lease_backoff {
        let reaper = Arc::clone(&proactive);
        membership.set_dead_read_policy(Some(Arc::new(move |dead, live| {
            reaper.may_reap(dead, live)
        })));
    }
    proactive
}
