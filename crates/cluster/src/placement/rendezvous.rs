//! Rendezvous (highest random weight) hashing: every node computes the same
//! owner for a key from the same members, and a member leaving moves only
//! its own keys. Ported from `cluster/Rendezvous.java` and
//! `cluster/ReaderPlacement.java`.

use oss_format::{NodeLease, java_order};

use super::hash::{ShardKey, decimal, murmur3};
use super::ramp::{RampConfig, admitted, ramp_permille};

// NUL excludes user index names. Only the partitioned source uses this
// namespace. All three writer ranking functions share this weight.
const PUBLICATION: &str = "\0branch-partition-v1";

/// Placement key shared by writer routing, hand-back and reader subscriptions.
pub fn publication_key(index: &str, shard: u32) -> ShardKey<'static> {
    ShardKey::new(
        PUBLICATION,
        i32::from(oss_blob::branch::live::partition(index, shard)),
    )
}

const WIDE: &str = "\0branch-striped-v1";

/// Use the same persisted layout for membership and journal selection.
pub fn journal_key(
    layout: oss_blob::branch::live::Partitions,
    index: &str,
    shard: u32,
) -> ShardKey<'static> {
    match layout {
        oss_blob::branch::live::Partitions::Standard => publication_key(index, shard),
        oss_blob::branch::live::Partitions::Wide => {
            ShardKey::new(WIDE, i32::from(layout.partition(index, shard)))
        }
    }
}

/// The weight of `node_id` for `key` joined by `sep` (`/` for a writer,
/// `#` for a reader), as the Java's `Murmur3HashFunction.hash(nodeId + "/" + key)`.
fn weight(node_id: &str, key: ShardKey<'_>, sep: &str) -> i32 {
    if key.index == PUBLICATION && sep == "/" {
        return oss_blob::branch::live::publication_weight(node_id, key.shard);
    }
    if key.index == WIDE
        && sep == "/"
        && i32::from(oss_blob::branch::live::Partitions::Wide.partition(node_id, 0)) == key.shard
    {
        return i32::MAX;
    }
    let mut digits = [0u8; 11];
    let shard = decimal(key.shard, &mut digits);
    murmur3(&[node_id, "/", key.index, sep, shard])
}

/// Whether `(a, a_id)` ranks before `(b, b_id)`: the higher weight, then
/// the lower id in Java's order.
fn before(a: i32, a_id: &str, b: i32, b_id: &str) -> bool {
    a > b || (a == b && java_order(a_id, b_id).is_lt())
}

/// The node of `node_ids` that owns `key`'s writes (`Rendezvous.owner` of
/// `index/shard`), or `None` for no candidates.
pub fn owner<'a>(
    key: ShardKey<'_>,
    node_ids: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let mut best: Option<(&'a str, i32)> = None;
    for id in node_ids {
        let w = weight(id, key, "/");
        if best.is_none_or(|(b, bw)| before(w, id, bw, b)) {
            best = Some((id, w));
        }
    }
    best.map(|(id, _)| id)
}

/// [`owner`] with the winner's weight, which a caller keeps to place the key
/// again over joiners alone ([`owner_with_added`]).
pub fn owner_weighted<'a>(
    key: ShardKey<'_>,
    node_ids: impl IntoIterator<Item = &'a str>,
) -> Option<(&'a str, i32)> {
    let mut best: Option<(&'a str, i32)> = None;
    for id in node_ids {
        let w = weight(id, key, "/");
        if best.is_none_or(|(b, bw)| before(w, id, bw, b)) {
            best = Some((id, w));
        }
    }
    best
}

/// The owner of `key` once `added` join members over which `best` (an id
/// and its weight) was the owner: rendezvous moves a key only to a joiner,
/// so only the joiners are hashed. Equal to [`owner`] over the old members
/// and the joiners, while `best` is still a member.
pub fn owner_with_added<'a>(
    key: ShardKey<'_>,
    best: (&'a str, i32),
    added: impl IntoIterator<Item = &'a str>,
) -> (&'a str, i32) {
    let mut best = best;
    for id in added {
        let w = weight(id, key, "/");
        if before(w, id, best.1, best.0) {
            best = (id, w);
        }
    }
    best
}

/// The `limit` members with `role` that rank highest for reading `key`
/// (`ReaderPlacement.candidatesFor`), best first, with the process's slow
/// start ([`super::ramp_config`]) read at the wall clock.
pub fn readers_for<'a>(
    key: ShardKey<'_>,
    members: impl IntoIterator<Item = &'a NodeLease>,
    role: &str,
    limit: usize,
) -> Vec<&'a str> {
    let config = super::ramp_config();
    let now = if config.is_on() {
        super::now_millis()
    } else {
        0
    };
    readers_for_at(key, members, role, limit, config, now)
}

/// [`readers_for`] with the slow start `config` at time `now`: a member
/// whose ramp has not yet admitted `key` ranks after every member that has
/// been, each group in the usual order. Each member is hashed once and only
/// `limit` are kept, so a search does not sort the fleet.
pub fn readers_for_at<'a>(
    key: ShardKey<'_>,
    members: impl IntoIterator<Item = &'a NodeLease>,
    role: &str,
    limit: usize,
    config: RampConfig,
    now: i64,
) -> Vec<&'a str> {
    readers_tiered_at(key, members, role, limit, (config, now), |_| Some(0))
}

/// [`readers_for`] with each member placed by its `tier` first: a lower
/// tier ranks before a higher one, `None` leaves the member out, and the
/// usual order holds within a tier. Rust-only (the holder ranking of
/// docs/specs/ebs-disk-weights): the order the Java shell shares is
/// [`readers_for`]'s, which this equals when every tier is the same.
pub fn readers_tiered<'a>(
    key: ShardKey<'_>,
    members: impl IntoIterator<Item = &'a NodeLease>,
    role: &str,
    limit: usize,
    tier: impl Fn(&NodeLease) -> Option<u8>,
) -> Vec<&'a str> {
    let config = super::ramp_config();
    let now = if config.is_on() {
        super::now_millis()
    } else {
        0
    };
    readers_tiered_at(key, members, role, limit, (config, now), tier)
}

/// [`readers_tiered`] with the slow start `config` at time `now`: the tier
/// sorts before the ramp, which sorts before the weight, and only `limit`
/// are kept, so a member past the cut in a better tier is still reached.
pub fn readers_tiered_at<'a>(
    key: ShardKey<'_>,
    members: impl IntoIterator<Item = &'a NodeLease>,
    role: &str,
    limit: usize,
    (config, now): (RampConfig, i64),
    tier: impl Fn(&NodeLease) -> Option<u8>,
) -> Vec<&'a str> {
    if limit == 0 {
        // ALLOC: none.
        return Vec::new();
    }
    // ALLOC: at most `limit` entries; the common two-reader route keeps two.
    let mut best: Vec<(u8, bool, i32, &'a str)> = Vec::with_capacity(limit.min(16));
    for lease in members {
        if !super::has_role(lease, role) {
            continue;
        }
        let Some(t) = tier(lease) else {
            continue;
        };
        let id = lease.node_id.as_str();
        let w = weight(id, key, "#");
        let ok = !config.is_on() || admitted(id, key, ramp_permille(lease, now, config));
        let at = best.partition_point(|(bt, bok, bw, b)| {
            *bt < t || (*bt == t && ((*bok && !ok) || (*bok == ok && before(*bw, b, w, id))))
        });
        if at < limit {
            if best.len() == limit {
                best.pop();
            }
            best.insert(at, (t, ok, w, id));
        }
    }
    // ALLOC: at most `limit` ids.
    best.into_iter().map(|(_, _, _, id)| id).collect()
}

/// The `limit` live ingest writers that reap the dead node `dead_id`, best
/// first: the members that rank highest by rendezvous on the dead node's id.
/// Every node computes the same answer from the same members; capacity and
/// load are ignored, and a member that is revoked or is `dead_id` is not a
/// candidate.
pub fn reapers_for<'a>(
    dead_id: &str,
    members: impl IntoIterator<Item = &'a NodeLease>,
    limit: usize,
) -> Vec<&'a str> {
    if limit == 0 {
        // ALLOC: none.
        return Vec::new();
    }
    // ALLOC: at most `limit` entries, the reaper count (two by default).
    let mut best: Vec<(i32, &'a str)> = Vec::with_capacity(limit.min(16));
    for lease in members {
        let id = lease.node_id.as_str();
        if lease.revoked || id == dead_id || !super::has_role(lease, super::ROLE_INGEST) {
            continue;
        }
        let w = murmur3(&["reap", "/", dead_id, "/", id]);
        let at = best.partition_point(|(bw, b)| before(*bw, b, w, id));
        if at < limit {
            if best.len() == limit {
                best.pop();
            }
            best.insert(at, (w, id));
        }
    }
    // ALLOC: at most `limit` ids.
    best.into_iter().map(|(_, id)| id).collect()
}
