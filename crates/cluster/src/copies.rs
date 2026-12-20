//! Copy counts for EBS mode (docs/specs/ebs-copy-confirm): which nodes a
//! writer asks to hold a commit's files, and when the confirmations it got
//! are enough to publish the commit.
//!
//! Pure over the leases a node already holds: no request. The writer
//! counts as one copy; a holder counts only while the process that
//! confirmed still holds a live lease, so a confirmation from a restarted
//! or dead process counts for nothing.

use std::collections::BTreeSet;

use oss_format::NodeLease;

use crate::placement::ROLE_SEARCH;

mod ranking;

pub use ranking::{PEER_TAIL, RANKED_PER_ASKED, holder_tier, peer_candidates, ranked};

/// The most copies a rule may ask for.
pub const MAX_COPIES: usize = 8;

/// How many copies, in how many zones, a commit needs before it is
/// published.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyRule {
    min_copies: usize,
    min_zones: usize,
}

impl Default for CopyRule {
    /// Two copies, the writer's included, in two zones.
    fn default() -> Self {
        Self {
            min_copies: 2,
            min_zones: 2,
        }
    }
}

impl CopyRule {
    /// A rule of `min_copies` copies in `min_zones` zones.
    ///
    /// # Errors
    ///
    /// A reason for `min_copies` 0 or past [`MAX_COPIES`], or `min_zones` 0
    /// or past `min_copies`.
    pub fn new(min_copies: usize, min_zones: usize) -> Result<Self, &'static str> {
        if min_copies == 0 || min_copies > MAX_COPIES {
            return Err("min_copies is 1 to 8");
        }
        if min_zones == 0 || min_zones > min_copies {
            return Err("min_zones is 1 to min_copies");
        }
        Ok(Self {
            min_copies,
            min_zones,
        })
    }

    /// Copies needed, the writer's included.
    #[must_use]
    pub fn min_copies(&self) -> usize {
        self.min_copies
    }

    /// Distinct known zones the copies must span.
    #[must_use]
    pub fn min_zones(&self) -> usize {
        self.min_zones
    }

    /// The most holders [`holders_to_ask`] names: the copies beyond the
    /// writer, or one a zone the copies must span when that is more (a
    /// writer of no known zone may share any holder's zone, so at
    /// `min_zones` 2 or more its holders span them all).
    #[must_use]
    pub fn max_asked(&self) -> usize {
        self.min_copies.saturating_sub(1).max(self.min_zones)
    }
}

/// One holder's confirmation: its node and the process that confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Confirmation<'a> {
    /// The holder's node id.
    pub node: &'a str,
    /// The ephemeral id of the process that confirmed.
    pub ephemeral: &'a str,
}

/// The lease of `node` among `members` when it is live at `now_millis`.
fn live<'a>(members: &'a [NodeLease], node: &str, now_millis: i64) -> Option<&'a NodeLease> {
    members
        .iter()
        .find(|l| l.node_id == node)
        .filter(|l| !l.is_expired_at(now_millis))
}

/// Whether `writer` and the holders that `confirmed` make enough copies,
/// in enough zones, under `rule`. The caller passes one entry a holder,
/// built only once that holder confirmed every request of the commit with
/// one ephemeral id. The writer counts once whatever its own lease says
/// (the commit register's compare-and-swap fences a deposed writer); a
/// holder counts once, only while `members` holds a lease for its node
/// naming the same process and not revoked or expired at `now_millis` (no
/// skew margin), and never when it is the writer. A zone counts when a
/// counted copy's lease names it, and the writer's copy spans one zone even
/// when its lease names none (so `min_zones` 1 holds on a fleet with no
/// zones).
///
/// A holder counts only while its lease advertises the search role: a
/// draining or warming node's confirmation counts for no swap once the
/// writer sees its lease.
#[must_use]
pub fn enough(
    rule: CopyRule,
    writer: &str,
    confirmed: &[Confirmation<'_>],
    members: &[NodeLease],
    now_millis: i64,
) -> bool {
    enough_with(
        rule,
        WriterCopy::Node(writer),
        confirmed,
        members,
        now_millis,
    )
}

/// The copy a commit has besides its holders'.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriterCopy<'a> {
    /// The writer node's own copy: one copy, in the zone its lease names
    /// (one zone when it names none).
    Node(&'a str),
    /// The object store's copy (the hybrid mode, where S3 stays durable):
    /// one copy in a zone of its own, since no zone's loss takes it.
    Regional,
    /// No copy but the holders' (a drain in EBS-only mode with no live
    /// writer): the rule's `min_copies` must all be holders.
    Absent,
}

impl<'a> WriterCopy<'a> {
    /// The writer's node, which is never counted or asked as a holder.
    fn node(self) -> Option<&'a str> {
        match self {
            Self::Node(node) => Some(node),
            Self::Regional | Self::Absent => None,
        }
    }

    /// The copies and zones the writer's copy brings: its node or the
    /// regional copy's marker, and the zone it is in when known.
    fn counted(self, members: &'a [NodeLease]) -> (Option<&'a str>, Option<&'a str>) {
        match self {
            Self::Node(node) => (
                Some(node),
                members
                    .iter()
                    .find(|l| l.node_id == node)
                    .and_then(NodeLease::zone),
            ),
            Self::Regional => (Some(REGIONAL), Some(REGIONAL)),
            Self::Absent => (None, None),
        }
    }
}

/// The regional copy's node and zone in the counts: a name no lease holds,
/// since node ids and zones never hold a NUL.
const REGIONAL: &str = "\0regional";

/// [`enough`] for any [`WriterCopy`].
#[must_use]
pub fn enough_with(
    rule: CopyRule,
    writer: WriterCopy<'_>,
    confirmed: &[Confirmation<'_>],
    members: &[NodeLease],
    now_millis: i64,
) -> bool {
    // ALLOC: one entry a confirmation, at most the holders asked.
    let mut nodes: BTreeSet<&str> = BTreeSet::new();
    // ALLOC: one entry a zone, at most the holders asked and the writer.
    let mut zones: BTreeSet<&str> = BTreeSet::new();
    let (node, zone) = writer.counted(members);
    nodes.extend(node);
    zones.extend(zone);
    for c in confirmed {
        let Some(lease) = live(members, c.node, now_millis) else {
            continue;
        };
        if lease.ephemeral_id != c.ephemeral || !searching(lease) || !nodes.insert(c.node) {
            continue;
        }
        if let Some(zone) = lease.zone() {
            zones.insert(zone);
        }
    }
    // A counted copy on a node is in some zone, named or not; the regional
    // copy's zone is apart from every node's.
    let regional = usize::from(writer == WriterCopy::Regional);
    let on_nodes = nodes.len().saturating_sub(regional);
    let spanned = zones
        .len()
        .saturating_sub(regional)
        .max(usize::from(on_nodes > 0))
        .saturating_add(regional);
    nodes.len() >= rule.min_copies && spanned >= rule.min_zones
}

/// Whether `lease` advertises the search role.
fn searching(lease: &NodeLease) -> bool {
    lease.roles().iter().any(|r| r == ROLE_SEARCH)
}

/// The holders `writer` asks for a commit of a shard whose live nodes
/// rank as `ranked` (the whole placement ranking, not cut at the reader
/// count), skipping `excluded` (nodes that refused or failed this commit):
/// first, while the writer and the nodes picked span fewer than
/// `min_zones` known zones, the first live node of each zone not yet
/// spanned; then, in ranking order, live nodes until there are
/// `min_copies - 1`. So it asks `max(min_copies - 1, zones still to span)`
/// nodes, at most [`CopyRule::max_asked`], and fewer when the fleet is
/// short, when [`enough`] stays false.
#[must_use]
pub fn holders_to_ask<'a>(
    rule: CopyRule,
    writer: &str,
    ranked: &[&'a str],
    excluded: &[&str],
    members: &[NodeLease],
    now_millis: i64,
) -> Vec<&'a str> {
    holders_to_ask_with(
        rule,
        WriterCopy::Node(writer),
        ranked,
        excluded,
        members,
        now_millis,
    )
}

/// [`holders_to_ask`] for any [`WriterCopy`]: with [`WriterCopy::Absent`]
/// it asks `min_copies` holders across `min_zones` zones, at most
/// `max(min_copies, min_zones)`.
#[must_use]
pub fn holders_to_ask_with<'a>(
    rule: CopyRule,
    writer: WriterCopy<'_>,
    ranked: &[&'a str],
    excluded: &[&str],
    members: &[NodeLease],
    now_millis: i64,
) -> Vec<&'a str> {
    let own = writer.node();
    let candidates = ranked
        .iter()
        .copied()
        .filter(|n| Some(*n) != own && !excluded.contains(n))
        // Only a node whose confirmation could count.
        .filter(|n| live(members, n, now_millis).is_some_and(searching));
    let (copy, zone) = writer.counted(members);
    let floor = usize::from(copy.is_some());
    // ALLOC: at most `max_asked`, one more with no writer copy: 8 at the
    // largest rule.
    let mut asked: Vec<&'a str> = Vec::with_capacity(
        rule.max_asked()
            .saturating_add(1usize.saturating_sub(floor)),
    );
    // ALLOC: one entry a zone spanned, at most `min_zones`.
    let mut zones: BTreeSet<&str> = zone.into_iter().collect();
    let zone_of = |node: &str| live(members, node, now_millis).and_then(NodeLease::zone);
    for node in candidates.clone() {
        // The writer's copy spans one zone, named or not.
        if zones.len().max(floor) >= rule.min_zones {
            break;
        }
        if asked.contains(&node) {
            continue;
        }
        if let Some(zone) = zone_of(node).filter(|z| !zones.contains(z)) {
            asked.push(node);
            zones.insert(zone);
        }
    }
    for node in candidates {
        if asked.len() >= rule.min_copies.saturating_sub(floor) {
            break;
        }
        if !asked.contains(&node) {
            asked.push(node);
        }
    }
    asked
}
