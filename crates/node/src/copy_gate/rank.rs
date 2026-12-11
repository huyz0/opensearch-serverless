//! Which nodes a shard's gate asks: the placement ranking over the live
//! leases, never this node, except that a repair's gates ask this node as
//! a holder of a shard on node disks (docs/specs/ebs-accept, EA-v-e): its
//! copy counts only through the holder path, as any other holder's.

use std::sync::atomic::Ordering;

use oss_cluster::copies::{CopyRule, WriterCopy, holders_to_ask_with};
use oss_cluster::placement::ShardKey;
use oss_format::NodeLease;

use super::{CopyGates, ShardGate};

/// The lease `leases` holds for `node`, unless revoked.
pub(super) fn lease_of<'a>(leases: &'a [NodeLease], node: &str) -> Option<&'a NodeLease> {
    leases.iter().find(|l| l.node_id == node && !l.revoked)
}

impl CopyGates {
    /// Marks these as a repair's gates: an ask that counts no writer's copy
    /// (a shard on node disks) may name this node as a holder. Never a
    /// drain's gates: a draining node must not count itself.
    pub fn ask_self(&self) {
        self.asks_self.store(true, Ordering::Relaxed);
    }
}

impl ShardGate {
    /// The shard's live search nodes, in placement order, cut at a few
    /// times the most the rule asks; the whole ranking when the cut and
    /// `writer`'s copy span fewer zones than the rule needs. This node is
    /// left out, unless these are a repair's gates and no writer's copy
    /// counts.
    pub(super) fn ranked<'a>(
        &self,
        rule: CopyRule,
        writer: WriterCopy<'_>,
        leases: &'a [NodeLease],
        now_millis: i64,
    ) -> Vec<&'a str> {
        let key = ShardKey::new(&self.index, i32::try_from(self.shard).unwrap_or(i32::MAX));
        let me = self.gates.node_id.as_str();
        // No node id is empty, so this leaves no node out.
        let left_out =
            if writer == WriterCopy::Absent && self.gates.asks_self.load(Ordering::Relaxed) {
                ""
            } else {
                me
            };
        oss_cluster::copies::ranked(key, rule, writer, (leases, left_out), now_millis)
    }

    /// The holders the rule asks over `leases` besides `writer`'s copy,
    /// skipping `excluded`.
    pub(super) fn to_ask<'a>(
        &self,
        rule: CopyRule,
        writer: WriterCopy<'_>,
        ranked: &[&'a str],
        excluded: &[String],
        leases: &[NodeLease],
        now_millis: i64,
    ) -> Vec<&'a str> {
        // ALLOC: one name a holder excluded.
        let excluded: Vec<&str> = excluded.iter().map(String::as_str).collect();
        holders_to_ask_with(rule, writer, ranked, &excluded, leases, now_millis)
    }
}
