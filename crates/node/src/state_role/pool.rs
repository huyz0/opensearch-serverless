//! The pool of state nodes that may hold data groups ([ADR 0909] P1, P2):
//! a register of group 1, `members/pool`, holding `replicas=<r>` and then
//! `id=node[@zone]` entries, and the target a group is moved toward, chosen
//! from it by rendezvous hashing with zones.
//!
//! [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use std::collections::BTreeSet;

use oss_state::NodeId;

/// The register in group 1 that holds the pool.
pub const POOL_KEY: &str = "members/pool";

/// Entries a pool holds at most (a cluster's node bound).
pub const MAX_POOL: usize = 512;

/// One node of the pool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Its id in every data group it joins.
    pub id: NodeId,
    /// Its node id on the transport.
    pub node: String,
    /// Its zone, when the pool names zones.
    pub zone: Option<String>,
}

/// The pool: how many voters a data group has, and who may hold one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pool {
    /// Voters a data group is brought to: 1, 3, 5 or 7.
    pub replicas: usize,
    /// The nodes, in the order written.
    pub entries: Vec<Entry>,
}

impl Pool {
    /// The node named by `id`, if the pool has it.
    #[must_use]
    pub fn node_of(&self, id: NodeId) -> Option<&str> {
        self.entries
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.node.as_str())
    }

    /// The id the pool gives `node`, if it has it.
    #[must_use]
    pub fn id_of(&self, node: &str) -> Option<NodeId> {
        self.entries.iter().find(|e| e.node == node).map(|e| e.id)
    }
}

/// Whether any `(id, node)` pair disagrees with the pool: the pool gives
/// that id another node, or that node another id. A pool id is the node's
/// id in every group, group 1 included, so the two must name alike.
#[must_use]
pub fn clashes<'a>(pool: &Pool, pairs: impl IntoIterator<Item = (NodeId, &'a str)>) -> bool {
    pairs.into_iter().any(|(id, node)| {
        pool.node_of(id).is_some_and(|n| n != node) || pool.id_of(node).is_some_and(|i| i != id)
    })
}

/// A pool from a register's bytes; `None` unless every rule holds: `r` odd
/// and at most 7, at least `r` and at most [`MAX_POOL`] entries, ids and
/// names not repeated, names 1 to 255 bytes, and a zone on every entry or
/// on none.
#[must_use]
pub fn parse(bytes: &[u8]) -> Option<Pool> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut parts = text.split(',');
    let replicas: usize = parts
        .next()?
        .trim()
        .strip_prefix("replicas=")?
        .parse()
        .ok()?;
    if !matches!(replicas, 1 | 3 | 5 | 7) {
        return None;
    }
    let mut entries: Vec<Entry> = Vec::new();
    for part in parts {
        if entries.len() >= MAX_POOL {
            return None;
        }
        let (id, rest) = part.split_once('=')?;
        let id: NodeId = id.trim().parse().ok()?;
        // Id 0 names no replica.
        if id == 0 {
            return None;
        }
        let (node, zone) = match rest.trim().split_once('@') {
            Some((n, z)) if !z.is_empty() && z.len() <= 255 => (n, Some(z.to_owned())),
            Some(_) => return None,
            None => (rest.trim(), None),
        };
        if node.is_empty()
            || node.len() > 255
            || entries.iter().any(|e| e.id == id || e.node == node)
        {
            return None;
        }
        // ALLOC: one entry, at most MAX_POOL.
        entries.push(Entry {
            id,
            node: node.to_owned(),
            zone,
        });
    }
    let zoned = entries.iter().filter(|e| e.zone.is_some()).count();
    let mixed = zoned != 0 && zoned != entries.len();
    (entries.len() >= replicas && !mixed).then_some(Pool { replicas, entries })
}

/// The register's bytes for `pool`.
#[must_use]
pub fn encode(pool: &Pool) -> Vec<u8> {
    let mut text = format!("replicas={}", pool.replicas);
    for e in &pool.entries {
        text.push(',');
        text.push_str(&e.id.to_string());
        text.push('=');
        text.push_str(&e.node);
        if let Some(z) = &e.zone {
            text.push('@');
            text.push_str(z);
        }
    }
    text.into_bytes()
}

/// The rank of `id` for `group`: the splitmix64 finaliser over the group
/// and the id. Pinned, so every node and version ranks alike.
#[must_use]
pub fn mix(group: u64, id: NodeId) -> u64 {
    let mut z = group ^ id.rotate_left(32);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Every pool entry not in `excluded`, best first for `group`.
#[must_use]
pub fn ranking<'a>(pool: &'a Pool, group: u64, excluded: &BTreeSet<NodeId>) -> Vec<&'a Entry> {
    let mut ranked: Vec<&Entry> = pool
        .entries
        .iter()
        .filter(|e| !excluded.contains(&e.id))
        .collect();
    ranked.sort_by_key(|e| (std::cmp::Reverse(mix(group, e.id)), e.id));
    ranked
}

/// The ids `group` is brought to: up to `r` from the ranking, at most one
/// a zone first, then the best of the rest.
#[must_use]
pub fn target(pool: &Pool, group: u64, excluded: &BTreeSet<NodeId>) -> Vec<NodeId> {
    let ranked = ranking(pool, group, excluded);
    let mut taken: Vec<NodeId> = Vec::with_capacity(pool.replicas);
    let mut zones: BTreeSet<&str> = BTreeSet::new();
    for e in &ranked {
        if taken.len() >= pool.replicas {
            break;
        }
        // An entry with no zone is a zone of its own.
        let fresh = e.zone.as_deref().is_none_or(|z| zones.insert(z));
        if fresh {
            taken.push(e.id);
        }
    }
    for e in &ranked {
        if taken.len() >= pool.replicas {
            break;
        }
        if !taken.contains(&e.id) {
            taken.push(e.id);
        }
    }
    taken
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(text: &str) -> Pool {
        parse(text.as_bytes()).expect("a pool")
    }

    #[test]
    fn a_pool_reads_back_as_written_and_bad_ones_are_refused() {
        let p = pool("replicas=3,4=n4@a,5=n5@b,6=n6@c,7=n7@a");
        assert_eq!(p.replicas, 3);
        assert_eq!(p.entries.len(), 4);
        assert_eq!(parse(&encode(&p)), Some(p.clone()));
        assert_eq!(p.node_of(5), Some("n5"));
        assert_eq!(p.id_of("n7"), Some(7));
        for bad in [
            "replicas=2,1=a,2=b",
            "replicas=3,1=a,2=b",
            "replicas=1,1=a,1=b",
            "replicas=1,1=a,2=a",
            "replicas=1,1=a@z,2=b",
            "replicas=1,1=",
            "replicas=1,1=a@",
            "1=a",
            "replicas=9,1=a",
            "replicas=1,0=a",
        ] {
            assert_eq!(parse(bad.as_bytes()), None, "{bad}");
        }
        let many: String = (1..=MAX_POOL.saturating_add(1))
            .map(|i| format!(",{i}=n{i}"))
            .collect();
        assert_eq!(parse(format!("replicas=1{many}").as_bytes()), None);
    }

    #[test]
    fn a_pair_clashes_when_the_pool_names_its_id_or_node_otherwise() {
        let p = pool("replicas=1,4=n4,5=n5");
        assert!(!clashes(&p, [(4, "n4"), (9, "n9")]));
        assert!(clashes(&p, [(4, "other")]));
        assert!(clashes(&p, [(9, "n5")]));
    }

    #[test]
    fn the_rank_is_pinned() {
        // Test vectors: a change to `mix` moves every group in a cluster.
        assert_eq!(mix(0, 0), 0);
        assert_eq!(mix(2, 1), 0xf2c6_924e_7dfe_d23e);
        assert_eq!(mix(7, 3), 0x0807_0fad_e332_6d87);
        assert_eq!(mix((1 << 62) | 5, 9), 0x5b0a_ee16_facc_c436);
    }

    #[test]
    fn a_target_takes_one_a_zone_first_and_skips_excluded_ids() {
        let p = pool("replicas=3,1=a@x,2=b@x,3=c@x,4=d@y,5=e@z");
        for group in 2..200_u64 {
            let t = target(&p, group, &BTreeSet::new());
            assert_eq!(t.len(), 3);
            let zones: BTreeSet<_> = t
                .iter()
                .map(|id| p.entries.iter().find(|e| e.id == *id).unwrap().zone.clone())
                .collect();
            assert_eq!(zones.len(), 3, "group {group}: {t:?}");
            let out: BTreeSet<NodeId> = [t[0]].into();
            assert!(!target(&p, group, &out).contains(&t[0]));
        }
    }

    #[test]
    fn groups_spread_over_the_pool_and_a_new_node_moves_few_of_them() {
        let five = pool("replicas=3,1=a,2=b,3=c,4=d,5=e");
        let six = pool("replicas=3,1=a,2=b,3=c,4=d,5=e,6=f");
        let none = BTreeSet::new();
        let mut held = [0_usize; 7];
        let mut moved = 0;
        for group in 2..1_002_u64 {
            let before = target(&five, group, &none);
            for id in &before {
                held[*id as usize] += 1;
            }
            let after = target(&six, group, &none);
            moved += before.iter().filter(|id| !after.contains(id)).count();
        }
        // Each of five nodes holds about 3/5 of 1,000 groups.
        for (id, count) in held.iter().enumerate().skip(1).take(5) {
            assert!((500..700).contains(count), "{id}: {count}");
        }
        // A sixth node takes about 3/6 of the replicas' worth: 500 moves.
        assert!((400..600).contains(&moved), "{moved}");
    }
}
