//! The fleet view pulled from a peer (ADR 0113, docs/specs/peer-view/SPEC.md).

use std::sync::{Arc, Mutex};

use oss_blob::S3Op;
use oss_cluster::lease::{Origin, PeerView, ViewSource};
use oss_cluster::{LeaseConfig, Membership};
use oss_testkit::budget;

use crate::leases::{Fleet, ids, lease};

pub(super) const MAX_AGE: i64 = 10_000;

/// Pulls from the next peer in a fixed shuffle, as a node would from a random one.
pub(super) struct Peers {
    pub(super) nodes: Vec<Arc<Membership>>,
    pub(super) me: usize,
    pub(super) next: Mutex<usize>,
    /// Ask the digest writer first, as the node's transport source does.
    pub(super) names: Option<Vec<String>>,
    /// The index of each node asked, in order.
    pub(super) asked: Mutex<Vec<usize>>,
}

impl ViewSource for Peers {
    fn pull(&self, attempt: usize) -> Option<PeerView> {
        if let (Some(names), 0) = (&self.names, attempt) {
            // As the node's source: with no writer named, or this node
            // the writer, a random peer is asked.
            let writer = self.nodes[self.me].digest_writer();
            let at = writer.and_then(|w| names.iter().position(|n| *n == w));
            if let Some(at) = at.filter(|at| *at != self.me) {
                self.asked.lock().unwrap().push(at);
                return self.nodes[at].export_view();
            }
        }
        let mut next = self.next.lock().unwrap();
        *next = (*next * 7 + 13) % 1_000_003;
        let others = self.nodes.len() - 1;
        let at = (self.me + 1 + *next % others) % self.nodes.len();
        self.asked.lock().unwrap().push(at);
        self.nodes[at].export_view()
    }
}

/// A source with one fixed answer.
pub(super) struct Fixed(pub(super) Mutex<Option<PeerView>>);

impl ViewSource for Fixed {
    fn pull(&self, _attempt: usize) -> Option<PeerView> {
        self.0.lock().unwrap().take()
    }
}

pub(super) fn cfg(max_members: usize) -> LeaseConfig {
    LeaseConfig {
        ttl_millis: 60_000,
        max_members,
        conditional_deletes: false,
    }
}

/// `n` enrolled nodes that have each read the store once.
pub(super) fn fleet_of(n: usize, f: &Fleet) -> (Vec<String>, Vec<Arc<Membership>>) {
    let names: Vec<String> = (0..n).map(|i| format!("n{i:04}")).collect();
    let nodes: Vec<Arc<Membership>> = names
        .iter()
        .map(|_| Arc::new(f.node_with(cfg(1024))))
        .collect();
    for (node, id) in nodes.iter().zip(&names) {
        node.renew(&lease(id)).unwrap();
    }
    for node in &nodes {
        node.refresh().unwrap();
    }
    (names, nodes)
}

/// `taker` with its copies of the members of `view` but itself dropped,
/// as a dead notice drops them, so the view's word on them is taken.
fn forgetting<'a>(taker: &'a Membership, view: &PeerView) -> &'a Membership {
    for l in view.live.iter().chain(&view.dead) {
        taker.forget_held_copy(&l.ephemeral_id);
    }
    taker
}

#[test]
fn a_young_peer_view_is_taken_and_costs_no_request() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    // n0004 is neither the writer nor listed anywhere yet: take n0000's view.
    let giver = &nodes[0];
    let view = giver.export_view().expect("it read the store");
    assert_eq!(view.live.len(), 3);
    let taker = &nodes[2];
    f.clock.advance(5_000);
    let before = f.total();
    let (refreshed, origin) = taker
        .refresh_from_peer(
            &Fixed(Mutex::new(Some(PeerView {
                age_millis: 5_000,
                ..view
            }))),
            MAX_AGE,
            MAX_AGE,
        )
        .unwrap();
    assert_eq!(origin, Origin::Peer);
    assert_eq!(f.total(), before, "no request");
    assert_eq!(refreshed.live.len(), 3);
}

#[test]
fn a_view_older_than_the_bound_is_not_taken() {
    let f = Fixed2::new();
    let (_, nodes) = fleet_of(3, &f.0);
    let view = nodes[0].export_view().unwrap();
    f.0.clock.advance(1_000);
    let before = f.0.total();
    let (_, origin) = nodes[2]
        .refresh_from_peer(
            &Fixed(Mutex::new(Some(PeerView {
                age_millis: MAX_AGE + 1,
                ..view
            }))),
            MAX_AGE,
            MAX_AGE,
        )
        .unwrap();
    assert_eq!(origin, Origin::Store);
    assert!(f.0.total() > before, "it read the store");
}

/// A fleet and nothing else, so a test names it.
struct Fixed2(Fleet);
impl Fixed2 {
    fn new() -> Self {
        Self(Fleet::new())
    }
}

#[test]
fn the_digest_writer_always_reads_the_store() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    f.clock.advance(25_000);
    for n in &nodes {
        n.renew(&lease(&n_id(n, &nodes))).unwrap();
    }
    let view = nodes[1].export_view().unwrap();
    // n0000 has the lowest id and a due digest.
    let (_, origin) = nodes[0]
        .refresh_from_peer(
            &Fixed(Mutex::new(Some(PeerView {
                age_millis: 0,
                ..view
            }))),
            MAX_AGE,
            MAX_AGE,
        )
        .unwrap();
    assert_eq!(origin, Origin::Store);
}

fn n_id(node: &Arc<Membership>, nodes: &[Arc<Membership>]) -> String {
    let at = nodes.iter().position(|n| Arc::ptr_eq(n, node)).unwrap();
    format!("n{at:04}")
}

#[test]
fn a_pulled_view_keeps_the_age_of_its_store_read() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    let view = nodes[0].export_view().unwrap();
    f.clock.advance(4_000);
    nodes[2]
        .refresh_from_peer(
            &Fixed(Mutex::new(Some(PeerView {
                age_millis: 4_000,
                ..view
            }))),
            MAX_AGE,
            MAX_AGE,
        )
        .unwrap();
    f.clock.advance(3_000);
    let again = nodes[2].export_view().unwrap();
    assert_eq!(
        again.age_millis, 7_000,
        "the age grows from the store read, not from the pull"
    );
}

#[test]
fn an_index_generation_older_than_the_one_held_is_refused() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    let mut view = nodes[0].export_view().unwrap();
    view.index_generation -= 1;
    let (_, origin) = nodes[2]
        .refresh_from_peer(&Fixed(Mutex::new(Some(view))), MAX_AGE, MAX_AGE)
        .unwrap();
    assert_eq!(origin, Origin::Store);
}

#[test]
fn an_expired_or_revoked_lease_in_a_pulled_view_is_dropped_and_a_long_list_refused() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    let mut view = nodes[0].export_view().unwrap();
    view.live[0].revoked = true;
    view.live[1].revoked = true;
    let (refreshed, origin) = forgetting(&nodes[1], &view)
        .refresh_from_peer(&Fixed(Mutex::new(Some(view.clone()))), MAX_AGE, MAX_AGE)
        .unwrap();
    assert_eq!(origin, Origin::Peer);
    assert_eq!(
        ids(&refreshed.live),
        vec!["n0001", "n0002"],
        "the revoked n0000 dropped, its own revoked copy replaced by its lease"
    );
    let (refreshed, origin) = nodes[2]
        .refresh_from_peer(&Fixed(Mutex::new(Some(view.clone()))), MAX_AGE, MAX_AGE)
        .unwrap();
    assert_eq!(
        origin,
        Origin::Store,
        "a member this node holds a lasting copy of is left out: the store is read"
    );
    assert_eq!(ids(&refreshed.live), vec!["n0000", "n0001", "n0002"]);
    let mut lapsed = nodes[0].export_view().unwrap();
    lapsed.live[1].expires_at_millis = 1;
    // Without its own copy of n0001, only the lapsed copy refuses the view.
    let before = f.total();
    let (refreshed, origin) = forgetting(&nodes[2], &lapsed)
        .refresh_from_peer(&Fixed(Mutex::new(Some(lapsed))), MAX_AGE, MAX_AGE)
        .unwrap();
    assert_eq!(
        origin,
        Origin::Store,
        "a copy live when the peer read it and run out since is refused"
    );
    assert!(f.total() > before, "it read the store");
    assert_eq!(ids(&refreshed.live), vec!["n0000", "n0001", "n0002"]);
    let small = Fleet::new();
    let node = small.node_with(cfg(2));
    node.renew(&lease("n0000")).unwrap();
    node.refresh().unwrap();
    let mut long = view;
    long.live = (0..3).map(|i| lease(&format!("n{i:04}"))).collect();
    long.live
        .iter_mut()
        .for_each(|l| l.expires_at_millis = i64::MAX);
    long.age_millis = 0;
    long.index_generation = 0;
    let (_, origin) = node
        .refresh_from_peer(&Fixed(Mutex::new(Some(long))), MAX_AGE, MAX_AGE)
        .unwrap();
    assert_eq!(origin, Origin::Store, "more members than the bound");
}

#[test]
fn this_nodes_own_lease_is_in_the_adopted_view_and_it_is_not_reported_as_having_left() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    let mut view = nodes[0].export_view().unwrap();
    view.live.retain(|l| l.node_id != "n0002");
    let (refreshed, origin) = nodes[2]
        .refresh_from_peer(&Fixed(Mutex::new(Some(view))), MAX_AGE, MAX_AGE)
        .unwrap();
    assert_eq!(origin, Origin::Peer);
    assert!(
        ids(&refreshed.live).contains(&"n0002"),
        "its own lease is laid over the answer"
    );
    assert!(refreshed.delta.left.iter().all(|l| l.node_id != "n0002"));
}

#[test]
fn a_member_that_died_naming_epochs_is_dead_in_the_adopted_view_not_missing() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    let mut view = nodes[0].export_view().unwrap();
    let mut dying = view.live[1].clone();
    dying.expires_at_millis = 1;
    dying.node_log = vec![oss_format::NodeLogEpoch {
        epoch: 7,
        trim: 0,
        landed: 0,
    }];
    let dying_id = dying.node_id.clone();
    view.live.remove(1);
    view.dead.push(dying);
    let mut quiet = view.live[0].clone();
    quiet.expires_at_millis = 1;
    quiet.node_id = "n0009".to_owned();
    view.dead.push(quiet);
    let (refreshed, _) = forgetting(&nodes[2], &view)
        .refresh_from_peer(&Fixed(Mutex::new(Some(view))), MAX_AGE, MAX_AGE)
        .unwrap();
    assert_eq!(
        refreshed
            .dead_with_epochs
            .iter()
            .map(|l| l.node_id.as_str())
            .collect::<Vec<_>>(),
        [dying_id.as_str()],
        "one that names epochs is dead, one that names none is nothing"
    );
    assert!(!ids(&refreshed.live).contains(&dying_id.as_str()));
}

#[test]
fn a_member_that_died_marked_for_quorum_epochs_is_dead_in_the_adopted_view() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    let mut view = nodes[0].export_view().unwrap();
    let mut dying = view.live[1].clone();
    dying.expires_at_millis = 1;
    dying.quorum_log = true;
    let dying_id = dying.node_id.clone();
    view.live.remove(1);
    view.dead.push(dying);
    let (refreshed, _) = forgetting(&nodes[2], &view)
        .refresh_from_peer(&Fixed(Mutex::new(Some(view))), MAX_AGE, MAX_AGE)
        .unwrap();
    assert_eq!(ids(&refreshed.dead_with_epochs), [dying_id.as_str()]);
}

#[test]
fn a_view_that_is_not_newer_than_the_one_held_is_refused() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    f.clock.advance(8_000);
    let view = nodes[0].export_view().unwrap();
    let take = |age| {
        nodes[2]
            .refresh_from_peer(
                &Fixed(Mutex::new(Some(PeerView {
                    age_millis: age,
                    ..view.clone()
                }))),
                20_000,
                20_000,
            )
            .unwrap()
            .1
    };
    assert_eq!(take(2_000), Origin::Peer);
    assert_eq!(take(9_000), Origin::Store, "a read older than the one held");
}

#[test]
fn a_clock_that_went_back_withholds_the_view_until_it_is_replaced() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    f.clock.advance(5_000);
    assert!(nodes[0].export_view().is_some());
    f.clock.advance(-4_000);
    assert!(nodes[0].export_view().is_none(), "no age can be told");
    f.clock.advance(20_000);
    nodes[0].refresh().unwrap();
    assert!(nodes[0].export_view().is_some(), "replaced by a store read");
}

#[test]
fn a_repeated_or_malformed_id_in_a_pulled_view_is_dropped() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    let mut view = nodes[0].export_view().unwrap();
    view.live.push(view.live[0].clone());
    let mut bad = view.live[0].clone();
    bad.node_id = "a/b".to_owned();
    view.live.push(bad);
    let (refreshed, _) = nodes[2]
        .refresh_from_peer(&Fixed(Mutex::new(Some(view))), MAX_AGE, MAX_AGE)
        .unwrap();
    assert_eq!(ids(&refreshed.live), ["n0000", "n0001", "n0002"]);
}

/// An idle hour of 20 nodes renewing and refreshing every 20 s at a 60 s
/// lifetime, each taking its view from a peer: the GETs the digest writer
/// and the others make.
/// A node bounded to `max` members that holds one store read, and the view
/// of another node with `live` and `dead` leases at its index generation.
fn bounded(max: usize, live: usize, dead: usize) -> (Origin, Vec<String>) {
    let f = Fleet::new();
    let node = f.node_with(cfg(max));
    node.renew(&lease("n0000")).unwrap();
    node.refresh().unwrap();
    let generation = node.export_view().unwrap().index_generation;
    let mut view = PeerView {
        index_generation: generation,
        age_millis: 0,
        ..PeerView::default()
    };
    view.live = (1..=live).map(|i| lease(&format!("n{i:04}"))).collect();
    view.live
        .iter_mut()
        .for_each(|l| l.expires_at_millis = i64::MAX);
    view.dead = (0..dead).map(|i| lease(&format!("d{i:04}"))).collect();
    let (refreshed, origin) = node
        .refresh_from_peer(&Fixed(Mutex::new(Some(view))), MAX_AGE, MAX_AGE)
        .unwrap();
    (
        origin,
        ids(&refreshed.live)
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    )
}

#[test]
fn a_view_with_exactly_the_most_members_is_taken_and_one_more_in_either_list_is_not() {
    assert_eq!(bounded(2, 2, 2).0, Origin::Peer, "at the bound");
    assert_eq!(
        bounded(2, 3, 0).0,
        Origin::Store,
        "one live member too many"
    );
    assert_eq!(
        bounded(2, 0, 3).0,
        Origin::Store,
        "one dead member too many"
    );
}

/// The GETs of an idle hour of 20 nodes, each advancing the clock by
/// `step` millis before its turn so that, with `step` of 1,000, the nodes
/// tick spread over the refresh period as real ones do: the writer's and
/// the others'.
fn idle_hour(step: i64) -> (u64, u64, u64) {
    let n = 20;
    let f = Fleet::new();
    let (names, nodes) = fleet_of(n, &f);
    let sources: Vec<Peers> = (0..n)
        .map(|me| Peers {
            nodes: nodes.clone(),
            me,
            next: Mutex::new(me + 1),
            names: Some(names.clone()),
            asked: Mutex::default(),
        })
        .collect();
    let (mut writer, mut others, mut puts, mut lists) = (0u64, 0u64, 0u64, 0u64);
    for _ in 0..180 {
        if step == 0 {
            f.clock.advance(20_000);
        }
        for i in 0..n {
            f.clock.advance(step);
            let (g, p, l) = (f.count(S3Op::Get), f.count(S3Op::Put), f.count(S3Op::List));
            nodes[i].renew(&lease(&names[i])).unwrap();
            let (refreshed, _) = nodes[i]
                .refresh_from_peer(&sources[i], 20_000, 25_000)
                .unwrap();
            assert_eq!(
                refreshed.live.len(),
                n,
                "every node of the idle fleet is live in every view taken"
            );
            let gets = f.count(S3Op::Get) - g;
            if i == 0 {
                writer += gets;
            } else {
                others += gets;
            }
            puts += f.count(S3Op::Put) - p;
            lists += f.count(S3Op::List) - l;
        }
    }
    let _ = puts;
    (writer, others, lists)
}

#[test]
fn an_idle_hour_with_peer_views_costs_what_the_table_says() {
    let (writer, others, lists) = idle_hour(0);
    let detail = format!("writer {writer}, others {others} GETs, {lists} LISTs");
    budget::check("lease.peer_view.idle.writer_gets_per_hour", writer, &detail);
    budget::check("lease.peer_view.idle.others_gets_per_hour", others, &detail);
    budget::check("lease.peer_view.idle.lists_per_hour", lists, &detail);
}

#[test]
fn an_idle_hour_with_nodes_ticking_spread_over_the_period_costs_what_the_table_says() {
    let (_, others, lists) = idle_hour(1_000);
    let detail = format!("others {others} GETs, {lists} LISTs");
    budget::check(
        "lease.peer_view.idle.spread_others_gets_per_hour",
        others,
        &detail,
    );
    assert_eq!(lists, 0);
}
