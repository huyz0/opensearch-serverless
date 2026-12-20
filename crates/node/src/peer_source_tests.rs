//! The peers a node copying a shard asks (docs/specs/ebs-peer-reads AC-4,
//! AC-6): none while the setting is off, none across zones or without a
//! zone, the gate's holders otherwise; and the same candidates for a
//! search's read missing the local copies (docs/specs/ebs-holder-routing).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, Emulator};
use oss_cluster::copies::{CopyRule, WriterCopy, peer_candidates};
use oss_cluster::placement::{ROLE_SEARCH, ShardKey};
use oss_format::NodeLease;
use oss_types::settings::{Live, Snapshot};

use super::*;
use crate::local_copy::NoPeer;

const NOW: i64 = 1_000_000;

struct Fixed(Arc<[NodeLease]>);

impl Leases for Fixed {
    fn current(&self) -> Arc<[NodeLease]> {
        Arc::clone(&self.0)
    }
}

fn lease(id: &str, zone: Option<&str>) -> NodeLease {
    let mut lease = NodeLease::new(id, &format!("e-{id}"), "127.0.0.1:1", NOW + 60_000);
    lease.set_zone(zone.map(str::to_owned));
    lease.set_roles([ROLE_SEARCH.to_owned()]);
    lease
}

fn live(pairs: &[(&str, &str)]) -> Arc<Live> {
    let live = Arc::new(Live::new());
    live.replace(Snapshot {
        generation: 1,
        values: pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<BTreeMap<_, _>>(),
    });
    live
}

/// Peers of `me` over `leases` under `settings`; the ids `connect` was
/// asked for are kept in the returned list.
fn fleet(
    me: &str,
    leases: Vec<NodeLease>,
    settings: &[(&str, &str)],
    facts: Option<ShardFacts>,
) -> (FleetPeers, Arc<Mutex<Vec<String>>>) {
    let connected: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&connected);
    let peers = FleetPeers::new(
        me,
        (Arc::new(Fixed(leases.into())), live(settings)),
        (
            Box::new(move |_, _| facts.clone()),
            Box::new(move |id, using: PeerUse| {
                seen.lock().unwrap().push(format!(
                    "{id}@{}{}",
                    using.deadline().as_millis(),
                    if using.lane().is_some() {
                        "/copy-lane"
                    } else {
                        ""
                    }
                ));
                Arc::new(Emulator::new(1 << 20, 1)) as Arc<dyn BlobStore>
            }),
        ),
        Box::new(|| NOW),
    );
    (peers, connected)
}

fn same_zone() -> Vec<NodeLease> {
    (0..6).map(|i| lease(&format!("n{i}"), Some("a"))).collect()
}

fn writer(id: &str) -> Option<ShardFacts> {
    Some(ShardFacts {
        min_copies: None,
        writer: Some(id.to_owned()),
        ..ShardFacts::default()
    })
}

const ON: &[(&str, &str)] = &[("serverless.copies.peer_reads", "copies")];

// docs/specs/ebs-peer-reads AC-6
#[test]
fn no_peer_while_peer_reads_are_off() {
    let (peers, connected) = fleet("n0", same_zone(), &[], writer("n1"));
    assert_eq!(peers.peers("logs/0").err(), Some(NoPeer::Off));
    let (peers, _) = fleet(
        "n0",
        same_zone(),
        &[("serverless.copies.peer_reads", "off")],
        writer("n1"),
    );
    assert_eq!(peers.peers("logs/0").err(), Some(NoPeer::Off));
    assert!(connected.lock().unwrap().is_empty());
}

#[test]
fn the_gates_holders_in_the_same_zone_are_asked_first() {
    let leases = same_zone();
    let (peers, _) = fleet("n0", leases.clone(), ON, writer("n1"));
    let got: Vec<String> = peers
        .peers("logs/3")
        .unwrap()
        .into_iter()
        .map(|p| p.id)
        .collect();
    let want = peer_candidates(
        ShardKey::new("logs", 3),
        CopyRule::default(),
        WriterCopy::Node("n1"),
        (&leases, "n0"),
        NOW,
    );
    assert_eq!(got, want);
    assert!(!got.is_empty());
    assert!(!got.iter().any(|id| id == "n0" || id == "n1"));
}

// docs/specs/ebs-peer-reads AC-4
#[test]
fn no_peer_in_another_zone_or_without_one() {
    let mut leases = same_zone();
    leases.push(lease("me", Some("b")));
    let (peers, connected) = fleet("me", leases, ON, writer("n1"));
    assert_eq!(
        peers.peers("logs/0").err(),
        Some(NoPeer::OtherZone),
        "every peer in zone a"
    );

    let mut leases = same_zone();
    leases.push(lease("me", None));
    let (peers, _) = fleet("me", leases, ON, writer("n1"));
    assert_eq!(
        peers.peers("logs/0").err(),
        Some(NoPeer::NoZone),
        "this node has no zone"
    );

    let mut leases: Vec<NodeLease> = (0..6).map(|i| lease(&format!("n{i}"), None)).collect();
    leases.push(lease("me", Some("a")));
    let (peers, _) = fleet("me", leases, ON, writer("n1"));
    assert_eq!(
        peers.peers("logs/0").err(),
        Some(NoPeer::OtherZone),
        "peers with no zone"
    );
    assert!(connected.lock().unwrap().is_empty());
}

#[test]
fn a_mixed_fleet_keeps_only_the_same_zone() {
    let mut leases = same_zone();
    leases.extend((0..6).map(|i| lease(&format!("b{i}"), Some("b"))));
    for shard in 0..32 {
        let (peers, _) = fleet("n0", leases.clone(), ON, writer("b1"));
        for peer in peers.peers(&format!("logs/{shard}")).unwrap_or_default() {
            assert!(peer.id.starts_with('n'), "{} is in zone b", peer.id);
        }
    }
}

#[test]
fn no_peer_for_an_unknown_index_or_a_bad_name() {
    let (peers, _) = fleet("n0", same_zone(), ON, None);
    assert_eq!(peers.peers("logs/0").err(), Some(NoPeer::Unknown));
    let (peers, _) = fleet("n0", same_zone(), ON, writer("n1"));
    assert_eq!(peers.peers("logs").err(), Some(NoPeer::Unknown));
    assert_eq!(peers.peers("logs/x").err(), Some(NoPeer::Unknown));
}

#[test]
fn the_indexs_own_count_widens_the_asked() {
    let leases: Vec<NodeLease> = (0..12)
        .map(|i| lease(&format!("n{i}"), Some("a")))
        .collect();
    let settings = &[
        ("serverless.copies.peer_reads", "copies"),
        ("serverless.copies.min_zones", "1"),
    ];
    let two = fleet("n0", leases.clone(), settings, writer("n1"))
        .0
        .peers("logs/0")
        .unwrap()
        .len();
    let five = fleet(
        "n0",
        leases,
        settings,
        Some(ShardFacts {
            min_copies: Some(5),
            writer: Some("n1".to_owned()),
            ..ShardFacts::default()
        }),
    )
    .0
    .peers("logs/0")
    .unwrap()
    .len();
    assert!(five > two, "{five} <= {two}");
}

const READ_THROUGH: &[(&str, &str)] = &[("serverless.copies.peer_reads", "read_through")];

// docs/specs/ebs-holder-routing AC-6
#[test]
fn read_through_still_copies_from_peers_at_the_copy_deadline() {
    let (peers, connected) = fleet("n0", same_zone(), READ_THROUGH, writer("n1"));
    let got = peers.peers("logs/3").unwrap();
    assert!(!got.is_empty());
    let want: Vec<String> = got
        .iter()
        .map(|p| format!("{}@{}", p.id, PEER_DEADLINE.as_millis()))
        .collect();
    assert_eq!(*connected.lock().unwrap(), want);
}

// docs/specs/ebs-holder-routing AC-1, AC-5
#[test]
fn a_reads_candidates_are_the_copiers_asked_only_under_read_through() {
    let leases = same_zone();
    for (settings, on) in [(&[][..], false), (ON, false), (READ_THROUGH, true)] {
        let (peers, connected) = fleet("n0", leases.clone(), settings, writer("n1"));
        let read = peers.read_peers("logs/3").unwrap();
        assert_eq!(read.on, on, "{settings:?}");
        let copier = fleet("n0", leases.clone(), READ_THROUGH, writer("n1"))
            .0
            .peers("logs/3")
            .unwrap();
        let ids: Vec<String> = copier.into_iter().map(|p| p.id).collect();
        assert_eq!(read.ids, ids);
        assert!(
            connected.lock().unwrap().is_empty(),
            "no store for a lookup"
        );
    }
    let (peers, connected) = fleet("n0", leases, READ_THROUGH, writer("n1"));
    assert!(peers.read_store("n2").is_some());
    let at = format!("n2@{}", READ_DEADLINE.as_millis());
    assert_eq!(*connected.lock().unwrap(), vec![at]);
}

// docs/specs/ebs-holder-routing AC-5
#[test]
fn a_read_has_no_candidate_in_another_zone_or_without_one() {
    let mut leases = same_zone();
    leases.push(lease("me", Some("b")));
    let (peers, _) = fleet("me", leases, READ_THROUGH, writer("n1"));
    assert_eq!(peers.read_peers("logs/0").err(), Some(NoPeer::OtherZone));

    let mut leases = same_zone();
    leases.push(lease("me", None));
    let (peers, _) = fleet("me", leases, READ_THROUGH, writer("n1"));
    assert_eq!(peers.read_peers("logs/0").err(), Some(NoPeer::NoZone));

    let mut leases: Vec<NodeLease> = (0..6).map(|i| lease(&format!("n{i}"), None)).collect();
    leases.push(lease("me", Some("a")));
    let (peers, _) = fleet("me", leases, READ_THROUGH, writer("n1"));
    assert_eq!(peers.read_peers("logs/0").err(), Some(NoPeer::OtherZone));
}

// docs/specs/ebs-holder-routing AC-9
#[test]
fn switching_back_to_off_stops_asking_at_the_next_read() {
    let live = live(READ_THROUGH);
    let peers = FleetPeers::new(
        "n0",
        (Arc::new(Fixed(same_zone().into())), Arc::clone(&live)),
        (
            Box::new(|_, _| writer("n1")),
            Box::new(|_, _| Arc::new(Emulator::new(1 << 20, 1)) as Arc<dyn BlobStore>),
        ),
        Box::new(|| NOW),
    );
    assert!(peers.read_peers("logs/3").unwrap().on);
    live.replace(Snapshot {
        generation: 2,
        values: BTreeMap::from([("serverless.copies.peer_reads".to_owned(), "off".to_owned())]),
    });
    assert!(!peers.read_peers("logs/3").unwrap().on);
    assert_eq!(peers.peers("logs/3").err(), Some(NoPeer::Off));
}

fn on_disks(writer: Option<&str>, committed_by: Option<&str>) -> Option<ShardFacts> {
    Some(ShardFacts {
        writer: writer.map(str::to_owned),
        committed_by: committed_by.map(str::to_owned),
        on_disks: true,
        ..ShardFacts::default()
    })
}

/// Three nodes in zone a (`me`, n1, n2), three in b (n3, n4, n5), `me`
/// in `zone`.
fn two_zones(zone: Option<&str>) -> Vec<NodeLease> {
    let mut leases = vec![
        lease("me", zone),
        lease("n1", Some("a")),
        lease("n2", Some("a")),
    ];
    leases.extend((3..6).map(|i| lease(&format!("n{i}"), Some("b"))));
    leases
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_shard_on_node_disks_asks_its_zone_then_its_writer_then_other_zones_and_always_reads_through() {
    let leases = two_zones(Some("a"));
    let (peers, _) = fleet("me", leases.clone(), &[], on_disks(None, Some("n4")));
    let read = peers.read_peers("logs/3").unwrap();
    assert!(read.on, "no other source, whatever the setting");
    let ranked = peer_candidates(
        ShardKey::new("logs", 3),
        CopyRule::default(),
        WriterCopy::Node("n4"),
        (&leases, "me"),
        NOW,
    );
    let zone = |id: &str| if id == "n1" || id == "n2" { "a" } else { "b" };
    let mut want: Vec<String> = ranked
        .iter()
        .filter(|id| zone(id) == "a")
        .map(|id| (*id).to_owned())
        .collect();
    want.push("n4".to_owned());
    want.extend(
        ranked
            .iter()
            .filter(|id| zone(id) == "b" && **id != "n4")
            .map(|id| (*id).to_owned()),
    );
    assert_eq!(read.ids, want);
    assert!(
        read.ids.iter().any(|id| zone(id) == "b" && id != "n4"),
        "{:?}",
        read.ids
    );
    // The copier asks the same, in every zone.
    let copier: Vec<String> = fleet("me", leases, ON, on_disks(None, Some("n4")))
        .0
        .peers("logs/3")
        .unwrap()
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(copier, want);
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_shard_on_node_disks_reads_with_no_zone_of_its_own_and_skips_a_writer_with_no_live_lease() {
    let (peers, _) = fleet(
        "me",
        two_zones(None),
        &[],
        on_disks(Some("gone"), Some("n4")),
    );
    let read = peers.read_peers("logs/0").unwrap();
    assert_eq!(
        read.ids.first().map(String::as_str),
        Some("n4"),
        "{:?}",
        read.ids
    );
    assert!(!read.ids.iter().any(|id| id == "gone" || id == "me"));
    // The current writer first, then the commit's.
    let (peers, _) = fleet("me", two_zones(None), &[], on_disks(Some("n5"), Some("n4")));
    let ids = peers.read_peers("logs/0").unwrap().ids;
    assert_eq!(&ids[..2], ["n5", "n4"]);
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_node_that_does_not_know_the_writer_ranks_as_the_gate_does_with_the_commits() {
    let leases = same_zone();
    let facts = Some(ShardFacts {
        committed_by: Some("n1".to_owned()),
        ..ShardFacts::default()
    });
    let (peers, _) = fleet("n0", leases.clone(), READ_THROUGH, facts);
    let want = peer_candidates(
        ShardKey::new("logs", 3),
        CopyRule::default(),
        WriterCopy::Node("n1"),
        (&leases, "n0"),
        NOW,
    );
    assert_eq!(peers.read_peers("logs/3").unwrap().ids, want);
}

#[test]
fn the_order_never_names_this_node_nor_one_twice() {
    let same = |id: &str| id.starts_with('a');
    let live = |id: &str| id != "dead";
    let got = on_disks_order(
        &["a1", "b1", "me", "a2", "b2"],
        [Some("b1"), Some("me")],
        ("me", &same, &live),
    );
    assert_eq!(got, ["a1", "a2", "b1", "b2"]);
    let got = on_disks_order(&["b1"], [Some("dead"), None], ("me", &same, &live));
    assert_eq!(got, ["b1"]);
}

// docs/specs/ebs-accept AC-7, ADR 0907
#[test]
fn the_holders_a_commit_names_come_first_in_their_zone_and_a_dead_one_is_skipped() {
    let facts = Some(ShardFacts {
        on_disks: true,
        committed_by: Some("n3".to_owned()),
        holders: vec!["n5".to_owned(), "gone".to_owned(), "n2".to_owned()],
        ..ShardFacts::default()
    });
    let (peers, _) = fleet("me", two_zones(Some("a")), &[], facts);
    let ids = peers.read_peers("logs/7").unwrap().ids;
    assert_eq!(ids.first().map(String::as_str), Some("n2"), "{ids:?}");
    let writer = ids.iter().position(|id| id == "n3").expect("writer");
    assert_eq!(
        ids.get(writer + 1).map(String::as_str),
        Some("n5"),
        "{ids:?}"
    );
    assert!(!ids.iter().any(|id| id == "gone"));
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_shard_on_node_disks_is_copied_from_its_read_candidates_on_the_copy_lane_whatever_the_setting()
{
    let leases = two_zones(Some("a"));
    let off = [("serverless.copies.peer_reads", "off")];
    for settings in [&[][..], &off[..], ON] {
        let facts = on_disks(None, Some("n4"));
        let (peers, connected) = fleet("me", leases.clone(), settings, facts);
        let ids = peers.read_peers("logs/3").unwrap().ids;
        let got: Vec<String> = peers
            .peers("logs/3")
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(got, ids, "{settings:?}");
        let lane: Vec<String> = ids
            .iter()
            .map(|id| format!("{id}@{}/copy-lane", PEER_DEADLINE.as_millis()))
            .collect();
        assert_eq!(*connected.lock().unwrap(), lane);
    }
    // A shard in the object store has none while peer reads are off.
    let (peers, connected) = fleet("me", leases, &off, writer("n1"));
    assert_eq!(peers.peers("logs/3").err(), Some(NoPeer::Off));
    assert!(connected.lock().unwrap().is_empty());
}
