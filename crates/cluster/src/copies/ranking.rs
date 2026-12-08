//! The ranking a shard's holders are picked from, shared by the writer's
//! gate and by a reader looking for a peer that holds the shard's extents
//! (docs/specs/ebs-peer-reads), so both answer alike over the same leases.

use std::collections::BTreeSet;

use oss_format::NodeLease;

use super::{CopyRule, WriterCopy, holders_to_ask_with};
use crate::placement::{ROLE_SEARCH, ShardKey, readers_for};

/// How many times the rule's most asked holders the ranking keeps.
pub const RANKED_PER_ASKED: usize = 4;

/// How many nodes past the holders a reader also asks: the gate's
/// substitutes come next in ranking order.
pub const PEER_TAIL: usize = 2;

/// The lease of `node` among `leases`, unless revoked.
fn lease_of<'a>(leases: &'a [NodeLease], node: &str) -> Option<&'a NodeLease> {
    leases.iter().find(|l| l.node_id == node && !l.revoked)
}

/// The shard `key`'s live search nodes other than `excluded` (the asking
/// writer, or a draining node), in placement order, cut at
/// [`RANKED_PER_ASKED`] times the most `rule` asks; the whole ranking when
/// the cut and `writer`'s copy span fewer zones than the rule needs.
#[must_use]
pub fn ranked<'a>(
    key: ShardKey<'_>,
    rule: CopyRule,
    writer: WriterCopy<'_>,
    (leases, excluded): (&'a [NodeLease], &str),
    now_millis: i64,
) -> Vec<&'a str> {
    let live = || {
        leases
            .iter()
            .filter(|l| l.node_id != excluded && !l.is_expired_at(now_millis))
    };
    let limit = rule.max_asked().saturating_mul(RANKED_PER_ASKED);
    let cut = readers_for(key, live(), ROLE_SEARCH, limit);
    let (copy, zone) = match writer {
        WriterCopy::Node(node) => (true, lease_of(leases, node).and_then(NodeLease::zone)),
        WriterCopy::Regional => (true, None),
        WriterCopy::Absent => (false, None),
    };
    let zones: BTreeSet<&str> = cut
        .iter()
        .filter_map(|n| lease_of(leases, n).and_then(NodeLease::zone))
        .chain(zone)
        // ALLOC: one zone a node of the cut, at most the cut.
        .collect();
    // A writer's copy spans one zone, named or not; the regional copy
    // one apart from every node's.
    let regional = usize::from(writer == WriterCopy::Regional);
    let spanned = zones.len().max(usize::from(copy)).saturating_add(regional);
    if cut.len() < limit || spanned >= rule.min_zones() {
        return cut;
    }
    readers_for(key, live(), ROLE_SEARCH, leases.len())
}

/// The nodes a reader asks for shard `key`'s extents, best first: the
/// holders the writer's gate asks (with none excluded: its cooldowns and
/// refusals are its own), then the next [`PEER_TAIL`] of the ranking, never
/// `reader` itself (dropped last, so the zone picks are the gate's). The
/// writer node, when `writer` names one, is excluded as the gate excludes
/// itself.
#[must_use]
pub fn peer_candidates<'a>(
    key: ShardKey<'_>,
    rule: CopyRule,
    writer: WriterCopy<'_>,
    (leases, reader): (&'a [NodeLease], &str),
    now_millis: i64,
) -> Vec<&'a str> {
    let excluded = match writer {
        WriterCopy::Node(node) => node,
        WriterCopy::Regional | WriterCopy::Absent => "",
    };
    let ranked = ranked(key, rule, writer, (leases, excluded), now_millis);
    let mut out = holders_to_ask_with(rule, writer, &ranked, &[], leases, now_millis);
    let tail: Vec<&'a str> = ranked
        .iter()
        .copied()
        .filter(|n| !out.contains(n))
        .take(PEER_TAIL)
        // ALLOC: at most PEER_TAIL ids.
        .collect();
    out.extend(tail);
    out.retain(|n| *n != reader);
    out
}
