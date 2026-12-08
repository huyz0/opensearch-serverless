//! The peers a node copying a shard asks (docs/specs/ebs-peer-reads AC-4,
//! AC-6): none while the setting is off, none across zones or without a
//! zone, the gate's holders otherwise.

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
            Box::new(move |id| {
                seen.lock().unwrap().push(id.to_owned());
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
        }),
    )
    .0
    .peers("logs/0")
    .unwrap()
    .len();
    assert!(five > two, "{five} <= {two}");
}
