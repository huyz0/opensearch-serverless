//! The heartbeat ring and the tracker of who answered lately (spec
//! `docs/specs/lease-heartbeat`).
//!
//! This is the pure part: which nodes watch a node, which watched nodes
//! have gone quiet, and whether the lease may be stamped as an anchor. It
//! sends nothing and reads no store, so it costs no S3 request.

use std::collections::HashMap;

pub use super::early_revoke::HEARTBEAT;
use oss_format::NodeLease;
use oss_types::settings::Source;

/// The role a lease lists when its node answers heartbeats. The Java reader
/// keeps the roles it does not know and ignores them.
pub const HEARTBEAT_ROLE: &str = "heartbeat";

/// How many nodes watch each node.
pub const WATCHERS: usize = 3;

/// Of the [`WATCHERS`], how many are taken from other zones first.
const FAR_WATCHERS: usize = 2;

/// What the setting asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    /// Leases alone decide liveness.
    Off,
    /// Heartbeats may revoke a silent node's lease.
    Verdict,
    /// Verdicts, and the lease is stamped as a long anchor.
    Anchor,
}

impl Mode {
    /// The mode `source` sets; an unknown word is an error from the setting.
    ///
    /// # Errors
    ///
    /// The setting's error for a word that is not one of its choices.
    pub fn from_source(source: &dyn Source) -> Result<Self, oss_types::settings::SettingError> {
        HEARTBEAT.get(source).map(|word| match word {
            "verdict" => Self::Verdict,
            "anchor" => Self::Anchor,
            _ => Self::Off,
        })
    }

    /// The mode a node acts on given the leases it holds: the anchor is
    /// stamped only when every live lease answers heartbeats, otherwise the
    /// node falls back to `Verdict`, never forward.
    pub fn effective(self, live: &[NodeLease]) -> Self {
        if self == Self::Anchor && !live.iter().all(answers_heartbeats) {
            Self::Verdict
        } else {
            self
        }
    }
}

/// Whether the node holding `lease` answers heartbeats.
pub fn answers_heartbeats(lease: &NodeLease) -> bool {
    lease.roles().iter().any(|r| r == HEARTBEAT_ROLE)
}

/// FNV-1a over the candidate and the watched node, finished with a 64-bit
/// avalanche (murmur3's `fmix64`), so every node ranks the same candidates
/// the same way with no coordination. FNV-1a alone leaves the ids that differ
/// in their last bytes ranked alike for every watched node, so one candidate
/// would watch nearly everyone and most would watch no one.
fn score(candidate: &str, watched: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in candidate.bytes().chain([0]).chain(watched.bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    hash ^ (hash >> 33)
}

/// The ids of the up to [`WATCHERS`] nodes that watch `node`, chosen by
/// rendezvous hash over the live nodes that answer heartbeats, never the
/// node itself, with up to two in other zones first when there are such
/// nodes: a lost zone then still leaves each of its nodes two live watchers,
/// as a verdict needs.
pub fn watchers(node: &NodeLease, live: &[NodeLease]) -> Vec<String> {
    // ALLOC: one entry a live node, at most max_members.
    let mut ranked: Vec<(u64, &NodeLease)> = live
        .iter()
        .filter(|l| l.node_id != node.node_id && answers_heartbeats(l))
        .map(|l| (score(&l.node_id, &node.node_id), l))
        .collect(); // ALLOC: one entry a live node, at most max_members.
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.node_id.cmp(&b.1.node_id)));
    // ALLOC: at most WATCHERS ids.
    let mut out: Vec<String> = Vec::with_capacity(WATCHERS);
    if node.zone().is_some() {
        for (_, far) in ranked.iter().filter(|(_, l)| l.zone() != node.zone()) {
            if out.len() == FAR_WATCHERS {
                break;
            }
            out.push(far.node_id.clone()); // ALLOC: one id, at most FAR_WATCHERS.
        }
    }
    for (_, l) in &ranked {
        if out.len() == WATCHERS {
            break;
        }
        if !out.contains(&l.node_id) {
            out.push(l.node_id.clone());
        }
    }
    out
}

/// The ids of up to `n` live nodes that answer heartbeats to probe `target`
/// through: never `target` or a node in `exclude` (its watchers and the asker),
/// ranked by the rendezvous hash under its own salt, so observers that exclude
/// the same ids pick the same peers, and they are not the watchers.
pub fn probe_peers(target: &str, live: &[NodeLease], exclude: &[String], n: usize) -> Vec<String> {
    // ALLOC: the salted watched id, one a verdict.
    ranked_peers(target, &format!("probe\0{target}"), live, exclude, n)
}

/// The ids of up to `n` live nodes that answer heartbeats for observer `me`
/// to sample before it judges: never `me` or a node in `exclude`, ranked by
/// the rendezvous hash under `salt`. A fresh salt each judgement samples
/// afresh, so no peer stays out of one observer's sample for good.
pub fn sample_peers(
    me: &str,
    live: &[NodeLease],
    exclude: &[String],
    n: usize,
    salt: u64,
) -> Vec<String> {
    // ALLOC: the salted observer id, one a judgement.
    ranked_peers(me, &format!("sample\0{me}\0{salt}"), live, exclude, n)
}

/// Up to `n` live nodes that answer heartbeats, never `target` or a node in
/// `exclude`, ranked by their score under `salted`.
fn ranked_peers(
    target: &str,
    salted: &str,
    live: &[NodeLease],
    exclude: &[String],
    n: usize,
) -> Vec<String> {
    // ALLOC: one entry a live node, at most max_members.
    let mut ranked: Vec<(u64, &str)> = live
        .iter()
        .filter(|l| l.node_id != target && answers_heartbeats(l) && !exclude.contains(&l.node_id))
        .map(|l| (score(&l.node_id, salted), l.node_id.as_str()))
        .collect(); // ALLOC: one entry a live node, at most max_members.
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    ranked
        .into_iter()
        .take(n)
        .map(|(_, id)| id.to_owned()) // ALLOC: at most `n` ids.
        .collect() // ALLOC: at most `n` ids.
}

/// [`probe_peers`] for the probes of a verdict on `target`, taken by
/// `my_zone`: the same ranking, with peers in a zone neither `target`'s nor
/// `my_zone` first, then peers outside `target`'s zone, then the rest. A
/// peer in the suspect's own zone says nothing when that zone is lost, and
/// one in a third zone tells a dead node from a cut between two zones; it is
/// preferred, never required.
pub fn zoned_probe_peers(
    target: &NodeLease,
    my_zone: Option<&str>,
    live: &[NodeLease],
    exclude: &[String],
    n: usize,
) -> Vec<String> {
    let all = probe_peers(&target.node_id, live, exclude, live.len());
    let rank = |id: &String| {
        let zone = live
            .iter()
            .find(|l| &l.node_id == id)
            .and_then(NodeLease::zone);
        match (target.zone(), zone) {
            (Some(t), Some(z)) if z != t && Some(z) != my_zone => 0,
            (Some(t), Some(z)) if z != t => 1,
            _ => 2,
        }
    };
    // ALLOC: one entry a live node, at most max_members.
    let mut ranked: Vec<(u8, String)> = all.into_iter().map(|id| (rank(&id), id)).collect();
    // A stable sort keeps the hash order within each rank.
    ranked.sort_by_key(|(r, _)| *r);
    ranked.into_iter().take(n).map(|(_, id)| id).collect() // ALLOC: at most `n` ids.
}

/// When each watched node last answered, on the watcher's monotonic clock.
#[derive(Debug, Default)]
pub struct Tracker {
    last_ack: HashMap<String, u64>,
    capacity: usize,
}

impl Tracker {
    /// A tracker that holds at most `capacity` watched nodes.
    pub fn new(capacity: usize) -> Self {
        Self {
            last_ack: HashMap::new(), // ALLOC: empty, grows to at most `capacity`.
            capacity,
        }
    }

    /// Starts watching `node` at `now_millis`, counting that as an answer so
    /// a new node is not suspect at once. Ignored past capacity.
    pub fn watch(&mut self, node: &str, now_millis: u64) {
        if self.last_ack.len() < self.capacity || self.last_ack.contains_key(node) {
            self.last_ack.entry(node.to_owned()).or_insert(now_millis); // ALLOC: one id, at most `capacity` entries.
        }
    }

    /// Records an answer from `node` at `now_millis`. A node not watched is
    /// ignored.
    pub fn ack(&mut self, node: &str, now_millis: u64) {
        if let Some(at) = self.last_ack.get_mut(node) {
            *at = (*at).max(now_millis);
        }
    }

    /// Stops watching the nodes not in `keep`.
    pub fn retain(&mut self, keep: &[String]) {
        self.last_ack.retain(|id, _| keep.contains(id));
    }

    /// The watched nodes silent for more than `suspect_after_millis`, sorted.
    pub fn suspects(&self, now_millis: u64, suspect_after_millis: u64) -> Vec<String> {
        // ALLOC: at most `capacity` ids.
        let mut out: Vec<String> = self
            .last_ack
            .iter()
            .filter(|(_, at)| now_millis.saturating_sub(**at) > suspect_after_millis)
            .map(|(id, _)| id.clone())
            .collect(); // ALLOC: at most `capacity` ids.
        out.sort();
        out
    }

    /// How many nodes are watched.
    pub fn len(&self) -> usize {
        self.last_ack.len()
    }

    /// Whether no node is watched.
    pub fn is_empty(&self) -> bool {
        self.last_ack.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lease(id: &str, zone: &str, hb: bool) -> NodeLease {
        let mut l = NodeLease::new(id, "e", "127.0.0.1:1", 1);
        let mut roles = Vec::new();
        if hb {
            roles.push(HEARTBEAT_ROLE.to_owned());
        }
        l.set_roles(roles);
        l.set_zone(Some(zone.to_owned()));
        l
    }

    fn fleet(n: usize) -> Vec<NodeLease> {
        (0..n)
            .map(|i| lease(&format!("n{i}"), if i % 2 == 0 { "a" } else { "b" }, true))
            .collect()
    }

    struct One(&'static str);
    impl Source for One {
        fn value(&self, _key: &str) -> Option<&str> {
            Some(self.0)
        }
    }
    struct Unset;
    impl Source for Unset {
        fn value(&self, _key: &str) -> Option<&str> {
            None
        }
    }

    #[test]
    fn the_setting_is_verdict_unless_set_and_refuses_an_unknown_word() {
        assert_eq!(Mode::from_source(&Unset).unwrap(), Mode::Verdict);
        assert_eq!(Mode::from_source(&One("off")).unwrap(), Mode::Off);
        assert_eq!(Mode::from_source(&One("verdict")).unwrap(), Mode::Verdict);
        assert_eq!(Mode::from_source(&One("anchor")).unwrap(), Mode::Anchor);
        assert!(Mode::from_source(&One("maybe")).is_err());
    }

    #[test]
    fn the_anchor_needs_every_live_lease_to_answer_heartbeats_else_it_falls_back_to_verdict() {
        let mut live = fleet(3);
        assert_eq!(Mode::Anchor.effective(&live), Mode::Anchor);
        live.push(lease("java", "a", false));
        assert_eq!(Mode::Anchor.effective(&live), Mode::Verdict);
        assert_eq!(Mode::Verdict.effective(&live), Mode::Verdict);
        assert_eq!(Mode::Off.effective(&live), Mode::Off);
    }

    #[test]
    fn the_rank_is_the_finished_fnv_1a_of_the_candidate_a_zero_byte_and_the_watched_node() {
        assert_eq!(score("a", "b"), 0xab78_f5ec_a36d_0e2b);
        assert_eq!(score("b", "a"), 0x127b_e539_c305_0e0c);
        assert_eq!(score("", ""), 0xb903_4ad3_7056_f5fb);
    }

    #[test]
    fn the_watching_is_spread_so_no_node_watches_a_large_share_of_a_fleet() {
        let live = fleet(100);
        let mut watched_by = vec![0_usize; 100];
        for node in &live {
            for w in watchers(node, &live) {
                watched_by[w[1..].parse::<usize>().unwrap()] += 1;
            }
        }
        // 100 nodes x 3 watchers: 3 each on average. Bounds are the measured
        // spread with room, far from the 89 and 0 of FNV-1a alone.
        assert!(watched_by.iter().all(|&c| c <= 12), "{watched_by:?}");
        assert!(
            watched_by.iter().filter(|&&c| c == 0).count() <= 10,
            "{watched_by:?}"
        );
    }

    #[test]
    fn a_node_is_watched_by_three_others_never_itself_and_in_the_same_order_everywhere() {
        let live = fleet(10);
        let w = watchers(&live[0], &live);
        assert_eq!(w.len(), WATCHERS);
        assert!(!w.contains(&"n0".to_owned()));
        let mut reversed = live.clone();
        reversed.reverse();
        assert_eq!(w, watchers(&live[0], &reversed));
    }

    fn zone_of<'a>(live: &'a [NodeLease], id: &str) -> Option<&'a str> {
        live.iter()
            .find(|l| l.node_id == id)
            .and_then(NodeLease::zone)
    }

    fn three_zones(n: usize) -> Vec<NodeLease> {
        (0..n)
            .map(|i| lease(&format!("n{i}"), ["a", "b", "c"][i % 3], true))
            .collect()
    }

    // docs/specs/zone-loss-takeover AC-2: a lost zone leaves each of its
    // nodes two live watchers.
    #[test]
    fn two_watchers_are_in_other_zones_when_there_are_such_nodes() {
        for live in [fleet(10), three_zones(30)] {
            for node in &live {
                let w = watchers(node, &live);
                assert_eq!(w.len(), WATCHERS);
                for far in &w[..2] {
                    assert_ne!(zone_of(&live, far), node.zone(), "{}", node.node_id);
                }
            }
        }
        // One node in another zone: one far watcher, the rest by rank.
        let mut lone = vec![lease("n0", "b", true)];
        lone.extend((1..6).map(|i| lease(&format!("n{i}"), "a", true)));
        let w = watchers(&lone[1], &lone);
        assert_eq!(w.len(), WATCHERS);
        assert_eq!(w[0], "n0");
        assert!(w[1..].iter().all(|o| zone_of(&lone, o) == Some("a")));
    }

    // docs/specs/zone-loss-takeover AC-2
    #[test]
    fn zoned_probes_take_a_third_zone_first_then_any_other_zone_then_the_rest() {
        let live = three_zones(30);
        let target = &live[0]; // zone a
        let exclude = watchers(target, &live);
        let peers = zoned_probe_peers(target, Some("b"), &live, &exclude, 3);
        assert_eq!(peers.len(), 3);
        assert!(
            peers.iter().all(|p| zone_of(&live, p) == Some("c")),
            "{peers:?}"
        );
        assert!(peers.iter().all(|p| p != "n0" && !exclude.contains(p)));
        let mut reversed = live.clone();
        reversed.reverse();
        assert_eq!(
            peers,
            zoned_probe_peers(target, Some("b"), &reversed, &exclude, 3)
        );
        // Only two nodes in c: the third probe is from b, never from a.
        let few: Vec<NodeLease> = live
            .iter()
            .filter(|l| l.zone() != Some("c") || l.node_id == "n2" || l.node_id == "n5")
            .cloned()
            .collect();
        let peers = zoned_probe_peers(target, Some("b"), &few, &[], 3);
        let zones: Vec<_> = peers.iter().map(|p| zone_of(&few, p)).collect();
        assert_eq!(zones, [Some("c"), Some("c"), Some("b")], "{peers:?}");
        // With no other zone left, the suspect's own zone still probes.
        let one_zone: Vec<NodeLease> = live
            .iter()
            .filter(|l| l.zone() == Some("a"))
            .cloned()
            .collect();
        assert_eq!(
            zoned_probe_peers(target, Some("a"), &one_zone, &[], 3).len(),
            3
        );
    }

    #[test]
    fn probe_peers_skip_the_target_and_the_excluded_and_are_the_same_everywhere() {
        let live = fleet(12);
        let exclude = watchers(&live[3], &live);
        let peers = probe_peers("n3", &live, &exclude, 3);
        assert_eq!(peers.len(), 3);
        assert!(peers.iter().all(|p| p != "n3" && !exclude.contains(p)));
        let mut reversed = live.clone();
        reversed.reverse();
        assert_eq!(peers, probe_peers("n3", &reversed, &exclude, 3));
        assert_eq!(
            probe_peers("n1", &live[..2], &[], 3).len(),
            1,
            "fewer than asked"
        );
    }

    #[test]
    fn nodes_without_the_handler_never_watch_and_a_small_fleet_has_fewer_watchers() {
        let mut live = fleet(2);
        live.push(lease("java", "a", false));
        assert_eq!(watchers(&live[0], &live), vec!["n1".to_owned()]);
        assert!(watchers(&live[0], &live[..1]).is_empty());
    }

    #[test]
    fn a_node_with_no_zone_still_gets_watchers() {
        let mut live = fleet(5);
        live[0].set_zone(None);
        assert_eq!(watchers(&live[0], &live).len(), WATCHERS);
    }

    #[test]
    fn a_silent_node_is_suspect_only_after_the_bound_and_an_answer_clears_it() {
        let mut t = Tracker::new(8);
        t.watch("a", 1_000);
        t.watch("b", 1_000);
        assert!(
            t.suspects(16_000, 15_000).is_empty(),
            "exactly at the bound"
        );
        assert_eq!(t.suspects(16_001, 15_000), vec!["a", "b"]);
        t.ack("a", 16_001);
        assert_eq!(t.suspects(16_001, 15_000), vec!["b"]);
        t.ack("a", 5);
        assert_eq!(
            t.suspects(30_000, 15_000),
            vec!["b"],
            "an older answer never rewinds"
        );
        t.ack("unknown", 1);
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn the_tracker_is_bounded_and_forgets_nodes_no_longer_watched() {
        let mut t = Tracker::new(2);
        assert!(t.is_empty());
        t.watch("a", 1);
        t.watch("b", 1);
        t.watch("c", 1);
        assert_eq!(t.len(), 2);
        t.watch("a", 99);
        assert_eq!(
            t.suspects(100, 50),
            vec!["a", "b"],
            "re-watching keeps the first answer time"
        );
        t.retain(&["b".to_owned()]);
        assert_eq!(t.len(), 1);
    }
}
