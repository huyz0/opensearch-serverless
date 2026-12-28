//! Peer views refused for the store when they would leave a live member
//! looking gone, the digest writer asked first (docs/specs/peer-view
//! AC-17 to AC-21), and which copy of a member listed twice is taken.

use std::sync::Mutex;

use oss_cluster::lease::{Origin, PeerView, ViewSource};

use crate::leases::Fleet;
use crate::leases::lease;
use crate::leases::peer_view::{Fixed, MAX_AGE, Peers, fleet_of};

#[test]
fn of_a_node_listed_twice_the_later_expiry_wins_whatever_the_order_and_a_tie_keeps_the_first() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    let base = nodes[0].export_view().unwrap();
    let pick = |first: (i64, &str), second: (i64, &str)| {
        let mut view = base.clone();
        view.live.retain(|l| l.node_id != "n0001");
        for (expiry, address) in [first, second] {
            let mut l = lease("n0001");
            l.expires_at_millis = expiry;
            l.address = address.to_owned();
            view.live.push(l);
        }
        let (refreshed, _) = nodes[2]
            .refresh_from_peer(&Fixed(Mutex::new(Some(view))), MAX_AGE, MAX_AGE)
            .unwrap();
        let held = refreshed
            .live
            .iter()
            .find(|l| l.node_id == "n0001")
            .unwrap();
        (held.expires_at_millis, held.address.clone())
    };
    // Later than the copy the taker holds, which would otherwise win.
    let soon = f.clock.now() + 70_000;
    assert_eq!(
        pick((soon, "a"), (soon + 5, "b")),
        (soon + 5, "b".to_owned())
    );
    // Each pick later than the last, so the copy the taker now holds loses.
    assert_eq!(
        pick((soon + 10, "a"), (soon + 7, "b")),
        (soon + 10, "a".to_owned())
    );
    assert_eq!(
        pick((soon + 20, "a"), (soon + 20, "b")),
        (soon + 20, "a".to_owned()),
        "a tie keeps the first"
    );
}

#[test]
fn a_view_with_a_copy_that_runs_out_before_the_next_refresh_is_refused_for_the_store() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    // The copies were renewed at the start: 60 s left, 45 s after a 15 s wait.
    f.clock.advance(15_000);
    let view = nodes[0].export_view().unwrap();
    let take = |next_refresh| {
        let before = f.total();
        let (refreshed, origin) = nodes[2]
            .refresh_from_peer(
                &Fixed(Mutex::new(Some(PeerView {
                    age_millis: 0,
                    ..view.clone()
                }))),
                MAX_AGE,
                next_refresh,
            )
            .unwrap();
        (origin, f.total() - before, refreshed.live.len())
    };
    let (origin, requests, live) = take(50_000);
    assert_eq!(origin, Origin::Store, "45 s left, the next refresh in 50 s");
    assert!(requests > 0, "it read the store");
    assert_eq!(live, 3);
    let (origin, requests, live) = take(10_000);
    assert_eq!(origin, Origin::Peer, "45 s left, the next refresh in 10 s");
    assert_eq!(requests, 0);
    assert_eq!(live, 3);
    let views = nodes[2].lease_reads().views();
    assert_eq!(
        views,
        [
            ("taken", 1),
            ("refused", 1),
            ("unanswered", 1),
            ("taken_age_millis", 0),
            ("served", 0)
        ],
        "one refused (its second pull unanswered: the source answers once), one taken at age 0"
    );
    f.clock.advance(20_000);
    let view = nodes[0].export_view().unwrap();
    let before = f.total();
    let (_, origin) = nodes[2]
        .refresh_from_peer(
            &Fixed(Mutex::new(Some(PeerView {
                age_millis: 0,
                ..view
            }))),
            MAX_AGE,
            10_000,
        )
        .unwrap();
    assert_eq!(
        origin,
        Origin::Store,
        "25 s left: under half a lifetime, which a store refresh would re-read"
    );
    assert!(f.total() > before);
}

#[test]
fn a_view_read_before_a_dead_notice_or_showing_dead_a_member_held_live_is_refused() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    let view = nodes[0].export_view().unwrap();
    f.clock.advance(2_000);
    let gone = view.live[1].ephemeral_id.clone();
    nodes[2].forget_held_copy(&gone);
    let take = |view: PeerView| {
        nodes[2]
            .refresh_from_peer(&Fixed(Mutex::new(Some(view))), MAX_AGE, MAX_AGE)
            .unwrap()
            .1
    };
    assert_eq!(
        take(PeerView {
            age_millis: 2_000,
            ..view
        }),
        Origin::Store,
        "read 2 s before the notice: it may still show that process live"
    );
    f.clock.advance(1_000);
    let mut dead = nodes[0].export_view().unwrap();
    let mut shown = dead.live.remove(0);
    shown.expires_at_millis = 1;
    shown.node_log = vec![oss_format::NodeLogEpoch {
        epoch: 3,
        trim: 0,
        landed: 0,
    }];
    dead.dead.push(shown);
    dead.age_millis = 0;
    assert_eq!(
        take(dead),
        Origin::Store,
        "shows dead a member this node holds a lasting live copy of"
    );
}

#[test]
fn the_first_pull_of_a_refresh_asks_the_digest_writer() {
    let f = Fleet::new();
    let (names, nodes) = fleet_of(4, &f);
    assert_eq!(nodes[3].digest_writer().as_deref(), Some("n0000"));
    let asked = Mutex::new(Vec::new());
    struct Asks<'a>(&'a Mutex<Vec<usize>>, &'a Peers);
    impl ViewSource for Asks<'_> {
        fn pull(&self, attempt: usize) -> Option<PeerView> {
            self.0.lock().unwrap().push(attempt);
            self.1.pull(attempt)
        }
    }
    let peers = Peers {
        nodes: nodes.clone(),
        me: 3,
        next: Mutex::new(4),
        names: Some(names),
        asked: Mutex::default(),
    };
    f.clock.advance(5_000);
    let (_, origin) = nodes[3]
        .refresh_from_peer(&Asks(&asked, &peers), MAX_AGE, MAX_AGE)
        .unwrap();
    assert_eq!(origin, Origin::Peer);
    assert_eq!(
        *asked.lock().unwrap(),
        [0],
        "the writer answered the first ask"
    );
}
