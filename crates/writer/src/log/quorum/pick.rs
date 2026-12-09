//! Which peers hold a writer's quorum log (docs/specs/ebs-quorum-writer
//! W5): one in each of two zones other than the writer's, by rendezvous,
//! so every writer reaches its own answer from the same list and nothing
//! keeps a table.

use oss_cluster::placement::murmur3;

/// A live node that advertises an open replica.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The node.
    pub node_id: String,
    /// Its zone.
    pub zone: String,
}

/// The candidates outside `own_zone` (and other than `writer`), grouped by
/// zone: each zone's candidates best first, and the zones ordered by their
/// best candidate's score. A candidate's score is
/// `murmur3("quorum-log", writer, node)`, ties broken by node id.
pub fn rank<'a>(
    writer: &str,
    own_zone: &str,
    candidates: &'a [Candidate],
) -> Vec<Vec<&'a Candidate>> {
    let score = |c: &Candidate| murmur3(&["quorum-log", writer, &c.node_id]);
    // ALLOC: one entry a candidate, from the live leases.
    let mut eligible: Vec<(i32, &Candidate)> = candidates
        .iter()
        .filter(|c| c.zone != own_zone && c.node_id != writer)
        .map(|c| (score(c), c))
        // ALLOC: bounded by the fragment or the live candidates.
        .collect();
    eligible.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.node_id.cmp(&a.1.node_id)));
    eligible.dedup_by(|a, b| a.1.node_id == b.1.node_id);
    // ALLOC: one list a zone, in the order its best candidate came.
    let mut zones: Vec<Vec<&Candidate>> = Vec::new();
    for (_, candidate) in eligible {
        match zones
            .iter_mut()
            .find(|z| z.first().is_some_and(|c| c.zone == candidate.zone))
        {
            Some(zone) => zone.push(candidate),
            // ALLOC: one list a zone, a handful.
            None => zones.push(vec![candidate]),
        }
    }
    zones
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(node: &str, zone: &str) -> Candidate {
        Candidate {
            node_id: node.to_owned(),
            zone: zone.to_owned(),
        }
    }

    #[test]
    fn zones_other_than_the_writers_come_grouped_best_first() {
        let all = [
            c("w", "a"),
            c("a2", "a"),
            c("b1", "b"),
            c("b2", "b"),
            c("c1", "c"),
            c("d1", "d"),
        ];
        let ranked = rank("w", "a", &all);
        assert_eq!(ranked.len(), 3, "zones b, c and d");
        for zone in &ranked {
            assert!(zone.iter().all(|x| x.zone == zone[0].zone && x.zone != "a"));
            for pair in zone.windows(2) {
                let s = |x: &Candidate| murmur3(&["quorum-log", "w", &x.node_id]);
                assert!(s(pair[0]) >= s(pair[1]));
            }
        }
        for pair in ranked.windows(2) {
            let best = |z: &Vec<&Candidate>| murmur3(&["quorum-log", "w", &z[0].node_id]);
            assert!(best(&pair[0]) >= best(&pair[1]));
        }
        // The same list in another order ranks the same.
        let mut shuffled = all.clone();
        shuffled.reverse();
        assert_eq!(rank("w", "a", &shuffled), ranked);
        // Another writer can rank otherwise; the writer itself never shows.
        assert!(
            rank("b1", "b", &all)
                .iter()
                .flatten()
                .all(|x| x.node_id != "b1")
        );
    }

    #[test]
    fn a_lone_zone_or_none_gives_what_there_is() {
        assert!(rank("w", "a", &[c("a2", "a")]).is_empty());
        assert_eq!(rank("w", "a", &[c("b1", "b"), c("b1", "b")]).len(), 1);
        assert_eq!(rank("w", "a", &[c("b1", "b"), c("b1", "b")])[0].len(), 1);
    }
}
