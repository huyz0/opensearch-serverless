//! The ranking a shard's holders are picked from, shared by the writer's
//! gate and by a reader looking for a peer that holds the shard's extents
//! (docs/specs/ebs-peer-reads), so both answer alike over the same leases.

use std::collections::BTreeSet;

use oss_format::{DiskClass, NodeLease};

use super::{CopyRule, WriterCopy, holders_to_ask_with};
use crate::placement::{ROLE_SEARCH, ShardKey, readers_tiered};

/// How many times the rule's most asked holders the ranking keeps.
pub const RANKED_PER_ASKED: usize = 4;

/// How many nodes past the holders a reader also asks: the gate's
/// substitutes come next in ranking order.
pub const PEER_TAIL: usize = 2;

/// The lease of `node` among `leases`, unless revoked.
fn lease_of<'a>(leases: &'a [NodeLease], node: &str) -> Option<&'a NodeLease> {
    leases.iter().find(|l| l.node_id == node && !l.revoked)
}

/// A node's tier for new holder picks (docs/specs/ebs-disk-weights): `ok`
/// and `low` first, `high` last, `flood` never a new pick.
#[must_use]
pub fn holder_tier(lease: &NodeLease) -> Option<u8> {
    match lease.disk {
        DiskClass::Ok | DiskClass::Low => Some(0),
        DiskClass::High => Some(1),
        DiskClass::Flood => None,
    }
}

/// No tier: the plain ranking, in which a node demoted by its disk class
/// still sits where it was picked while it held the shard.
fn untiered(_lease: &NodeLease) -> Option<u8> {
    Some(0)
}

/// The shard `key`'s live search nodes other than `excluded` (the asking
/// writer, or a draining node), in placement order by [`holder_tier`]
/// first, cut at [`RANKED_PER_ASKED`] times the most `rule` asks; the whole
/// ranking when the cut and `writer`'s copy span fewer zones than the rule
/// needs.
#[must_use]
pub fn ranked<'a>(
    key: ShardKey<'_>,
    rule: CopyRule,
    writer: WriterCopy<'_>,
    leases: (&'a [NodeLease], &str),
    now_millis: i64,
) -> Vec<&'a str> {
    ranked_by(key, (rule, writer), leases, now_millis, holder_tier)
}

/// [`ranked`] with nodes placed by `tier`.
fn ranked_by<'a>(
    key: ShardKey<'_>,
    (rule, writer): (CopyRule, WriterCopy<'_>),
    (leases, excluded): (&'a [NodeLease], &str),
    now_millis: i64,
    tier: fn(&NodeLease) -> Option<u8>,
) -> Vec<&'a str> {
    let live = || {
        leases
            .iter()
            .filter(|l| l.node_id != excluded && !l.is_expired_at(now_millis))
    };
    let limit = rule.max_asked().saturating_mul(RANKED_PER_ASKED);
    let cut = readers_tiered(key, live(), ROLE_SEARCH, limit, tier);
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
    readers_tiered(key, live(), ROLE_SEARCH, leases.len(), tier)
}

/// The nodes a reader asks for shard `key`'s extents, best first: the
/// holders the writer's gate asks (with none excluded: its cooldowns and
/// refusals are its own); then, while a live node's disk class changes the
/// ranking, the holders it would ask with no disk tiers, so a holder no
/// longer picked for its disk (whose sets it keeps until released) is still
/// asked; then the next [`PEER_TAIL`] of the gate's ranking, where its
/// substitutes come from. Never `reader` itself (dropped last, so the zone
/// picks are the gate's). The writer node, when `writer` names one, is
/// excluded as the gate excludes itself.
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
    let leases_of = (leases, excluded);
    let ranked = ranked(key, rule, writer, leases_of, now_millis);
    let mut out = holders_to_ask_with(rule, writer, &ranked, &[], leases, now_millis);
    let demoted = leases
        .iter()
        .any(|l| !l.revoked && !l.is_expired_at(now_millis) && holder_tier(l) != Some(0));
    if demoted {
        let plain = ranked_by(key, (rule, writer), leases_of, now_millis, untiered);
        for node in holders_to_ask_with(rule, writer, &plain, &[], leases, now_millis) {
            if !out.contains(&node) {
                // ALLOC: at most the rule's asked holders more.
                out.push(node);
            }
        }
    }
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
