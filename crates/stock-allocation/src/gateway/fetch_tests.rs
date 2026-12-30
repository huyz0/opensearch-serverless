use oss_stock_cluster_state::routing::Index;
use oss_stock_wire::exception::WireException;
use oss_stock_wire::gateway::{
    GatewayStartedShard, MetadataSnapshot, ReplicationCheckpoint, StoreFileMetadata,
    StoreFilesEntry, StoreFilesMetadata,
};
use oss_transport::exception::RemoteException;
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::version::WireVersion;

use super::*;

fn node(id: &str) -> DiscoveryNode {
    DiscoveryNode {
        name: id.into(),
        id: id.into(),
        ephemeral_id: format!("{id}-eph"),
        host_name: id.into(),
        host_address: "10.0.0.1".into(),
        address: TransportAddress {
            ip: "10.0.0.1".parse().unwrap(),
            host: "10.0.0.1".into(),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: Vec::new(),
        version: WireVersion::SHELL,
    }
}

fn shard(id: i32) -> ShardId {
    ShardId::new(
        &Index {
            name: "i".into(),
            uuid: "u".into(),
        },
        id,
    )
}

fn file(name: &str) -> StoreFileMetadata {
    StoreFileMetadata {
        name: name.into(),
        length: 1,
        checksum: "abcd".into(),
        written_by: "10.0.0".into(),
        hash: vec![1, 2, 3],
    }
}

fn started(id: &str) -> Answer {
    Answer::Started(Box::new(GatewayStartedShard {
        allocation_id: Some(id.into()),
        primary: true,
        store_exception: None,
        checkpoint: None,
    }))
}

/// One fetching round over `nodes`; the round handed out.
fn ask(f: &mut Fetcher, nodes: &[&DiscoveryNode]) -> u64 {
    let all = nodes.iter().map(|n| n.id.as_str()).collect();
    let (mut asked, mut reroute) = (None, false);
    f.fetch_data(&all, nodes, Vec::new(), &mut asked, &mut reroute);
    asked.map_or(0, |(round, _)| round)
}

#[test]
fn bytes_count_every_string_checkpoint_file_and_exception() {
    let plain = started("abc").bytes();
    assert_eq!(plain, FIXED + 3);
    let checkpoint = ReplicationCheckpoint {
        shard: oss_stock_wire::shard::ShardId {
            index: oss_stock_wire::shard::Index {
                name: "i".into(),
                uuid: "u".into(),
            },
            id: 0,
        },
        primary_term: 1,
        segments_gen: 1,
        segment_infos_version: 1,
        length: 0,
        codec: "Lucene104".into(),
        metadata: vec![("_0.cfs".into(), file("_0.cfs"))],
        created_timestamp: 0,
    };
    let exception = WireException {
        exception: RemoteException {
            message: Some("lock".into()),
            cause: Some(Box::new(RemoteException {
                message: Some("timed out".into()),
                ..RemoteException::default()
            })),
            ..RemoteException::default()
        },
        raw: vec![0; 10],
    };
    let full = Answer::Started(Box::new(GatewayStartedShard {
        allocation_id: Some("abc".into()),
        primary: true,
        store_exception: Some(exception),
        checkpoint: Some(checkpoint),
    }));
    let one_file = FIXED + 6 + 4 + 3;
    let expected = plain + (FIXED + 9 + 6 + one_file) + (FIXED + 10 + 4 + 9);
    assert_eq!(full.bytes(), expected);
    let store = Answer::Store(Box::new(StoreFilesEntry {
        store: StoreFilesMetadata {
            shard: oss_stock_wire::shard::ShardId {
                index: oss_stock_wire::shard::Index {
                    name: "i".into(),
                    uuid: "u".into(),
                },
                id: 0,
            },
            snapshot: MetadataSnapshot {
                files: vec![file("_0.cfs"), file("_0.si")],
                commit_user_data: Vec::new(),
                num_docs: 0,
            },
            leases: Vec::new(),
        },
        exception: None,
    }));
    assert_eq!(store.bytes(), FIXED + one_file + (FIXED + 5 + 4 + 3));
}

#[test]
fn kept_bytes_follow_answers_replaced_cleared_and_dropped() {
    let (n1, n2) = (node("n1"), node("n2"));
    let mut f = Fetcher::default();
    let round = ask(&mut f, &[&n1, &n2]);
    f.answered(
        "n1",
        round,
        [(shard(0), started("a")), (shard(1), started("bb"))],
        |_| true,
    );
    assert_eq!(f.bytes(), started("a").bytes() + started("bb").bytes());
    // A late duplicate, a stale round and a stranger change nothing.
    f.answered("n1", round, [(shard(0), started("zzzz"))], |_| true);
    f.answered(
        "n2",
        round.saturating_add(1),
        [(shard(0), started("a"))],
        |_| true,
    );
    f.answered("n9", round, [(shard(0), started("a"))], |_| true);
    assert_eq!(f.in_flight(), 1);
    assert_eq!(f.bytes(), started("a").bytes() + started("bb").bytes());
    // A shard not batched is not kept.
    f.answered(
        "n2",
        round,
        [(shard(0), started("a")), (shard(5), started("x"))],
        |s| s.id < 5,
    );
    assert_eq!(f.bytes(), 2 * started("a").bytes() + started("bb").bytes());
    f.clear_shard(&shard(0));
    assert_eq!(f.bytes(), started("bb").bytes());
    f.clear_node("n1");
    assert_eq!(f.bytes(), 0);
}

#[test]
fn failures_and_refusals_only_count_for_the_round_asked() {
    let (n1, n2) = (node("n1"), node("n2"));
    let mut f = Fetcher::default();
    let round = ask(&mut f, &[&n1, &n2]);
    let old = round.saturating_sub(1);
    f.failed("n1", old, false);
    f.refused("n1", old);
    f.failed("n9", round, false);
    f.refused("n9", round);
    f.unask("n9", round);
    assert_eq!(f.in_flight(), 2);
    f.refused("n1", round);
    // Refused once, it stays so: a later failure does not apply.
    f.failed("n1", round, false);
    f.refused("n1", round);
    assert_eq!((f.in_flight(), f.refused_nodes()), (1, 1));
    f.failed("n2", round, false);
    f.failed("n2", round, true);
    // Taking back a request not out (or of another round) does nothing.
    f.unask("n2", round);
    f.unask("n1", old);
    assert_eq!(f.in_flight(), 0);
    let next = ask(&mut f, &[&n1, &n2]);
    // The failed node was dropped at data time; asked again next round.
    assert_eq!(next, 0);
    assert_eq!(ask(&mut f, &[&n1, &n2]), round.saturating_add(1));
    f.unask("n2", round.saturating_add(1));
    assert_eq!(f.in_flight(), 0);
}

#[test]
fn ignored_nodes_are_kept_until_the_data_completes() {
    let n1 = node("n1");
    let mut f = Fetcher::default();
    let all = ["n1"].into_iter().collect();
    let (mut asked, mut reroute) = (None, false);
    let ignored = vec![(shard(0), vec!["n7".to_owned()])];
    assert!(matches!(
        f.fetch_data(&all, &[&n1], ignored, &mut asked, &mut reroute),
        Fetched::Waiting
    ));
    let (round, _) = asked.unwrap();
    f.answered("n1", round, [(shard(0), started("a"))], |_| true);
    let (mut asked, mut reroute) = (None, false);
    let Fetched::Data(data) = f.fetch_data(&all, &[&n1], Vec::new(), &mut asked, &mut reroute)
    else {
        panic!("complete");
    };
    assert!(reroute && asked.is_none());
    assert!(
        data.ignored
            .get(&shard(0))
            .is_some_and(|n| n.contains("n7"))
    );
    assert_eq!(data.nodes.len(), 1);
    // Taken with the data: the next complete data has none.
    let (mut asked, mut reroute) = (None, false);
    let Fetched::Data(data) = f.fetch_data(&all, &[&n1], Vec::new(), &mut asked, &mut reroute)
    else {
        panic!("complete");
    };
    assert!(!reroute && data.ignored.is_empty());
    // A node gone from the cluster is forgotten with its answers.
    let none = std::collections::HashSet::new();
    f.fetch_data(&none, &[], Vec::new(), &mut None, &mut false);
    assert_eq!(f.bytes(), 0);
}
