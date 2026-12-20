//! docs/specs/ebs-health AC-2 to AC-5: health reads what live leases say
//! of indices on node disks, with no request of its own.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use std::sync::Arc;

use cluster_support::{get, rig, sent};
use oss_blob::{BlobStore, S3Op};
use oss_cluster::heads::ShardHeadStore;
use oss_cluster::{LeaseConfig, LivenessOracle, Membership, SystemClock};
use oss_coordinator::cluster::health::{HeadRead, IndexInput, Status};
use oss_format::{EBS_FORMAT, EbsNamed, IndexRecord, NodeLease};
use oss_meta::{DeleteMode, DescriptorStore};
use oss_node::health_route::{HealthSource, IndexEbs, StoreHealth};

fn named(count: u32, uuids: &[&str]) -> Option<EbsNamed> {
    Some(EbsNamed {
        count,
        uuids: uuids.iter().map(|u| (*u).to_owned()).collect(),
    })
}

fn membership(store: &Arc<dyn BlobStore>) -> Arc<Membership> {
    Arc::new(
        Membership::new(
            Arc::clone(store),
            "",
            Arc::new(SystemClock),
            LeaseConfig {
                ttl_millis: 30_000,
                max_members: 8,
                conditional_deletes: false,
            },
        )
        .expect("membership"),
    )
}

/// The health source, its membership and its heads.
fn store_health(store: &Arc<dyn BlobStore>) -> (StoreHealth, Arc<Membership>, ShardHeadStore) {
    let clock = Arc::new(SystemClock);
    let members = membership(store);
    let oracle = Arc::new(LivenessOracle::new(Arc::clone(&members)));
    let heads = || {
        ShardHeadStore::new(
            Arc::clone(store),
            "",
            clock.clone(),
            30_000,
            Arc::clone(&oracle),
        )
        .expect("heads")
    };
    let (one, two) = (heads(), heads());
    let source = StoreHealth::new(
        Arc::clone(&members),
        oracle,
        one,
        DescriptorStore::new(Arc::clone(store), "", DeleteMode::Conditional).expect("names"),
        clock,
    );
    (source, members, two)
}

/// Node `id`'s lease written as `set` says, by a membership of its own.
fn enroll(store: &Arc<dyn BlobStore>, id: &str, set: impl FnOnce(&mut NodeLease)) {
    let mut lease = NodeLease::new(id, &format!("e-{id}"), id, 0);
    set(&mut lease);
    membership(store).renew(&lease).expect("enrolled");
}

fn create(r: &cluster_support::Rig, name: &str, on_disks: bool) {
    let uuid = format!("{name}-uuid");
    let mut record = IndexRecord::new(name, &uuid, 2);
    if on_disks {
        record.format = EBS_FORMAT;
    }
    r.descriptors
        .create(&record, 1, &mut vec![0u8; 1 << 16])
        .expect("created");
}

// docs/specs/ebs-health AC-2, AC-3, AC-5
#[test]
fn an_index_on_node_disks_takes_its_colour_from_the_leases_with_no_request() {
    let r = rig();
    create(&r, "disks", true);
    create(&r, "plain", false);
    let (health, members, heads) = store_health(&r.store);
    heads
        .acquire("disks", 0, "w1", "e-w1", Some("disks-uuid"))
        .expect("won");
    heads
        .acquire("plain", 0, "w1", "e-w1", Some("plain-uuid"))
        .expect("won");
    let green = IndexEbs {
        on_disks: true,
        status: Status::Green,
    };
    members.refresh().expect("refreshed");
    assert_eq!(health.index_ebs("disks").2, green);
    let (_, before) = sent(&r, || health.index_ebs("disks"));
    let (_, plain_cost) = sent(&r, || health.index("disks"));

    // The writer's epoch is degraded: its shards' index is yellow.
    enroll(&r.store, "w1", |l| l.ebs.degraded = true);
    members.refresh().expect("refreshed");
    assert_eq!(health.index_ebs("disks").2.status, Status::Yellow);
    assert_eq!(health.index_ebs("plain").2, IndexEbs::default(), "hybrid");

    // Another node's walk found no copy of it: red.
    enroll(&r.store, "n2", |l| l.ebs.lost = named(1, &["disks-uuid"]));
    members.refresh().expect("refreshed");
    let (read, after) = sent(&r, || health.index_ebs("disks"));
    assert_eq!(read.2.status, Status::Red);
    assert!(
        matches!(read.0, IndexInput::Shards(ref s) if s[0].1 == HeadRead::Owned { held: true })
    );
    let gets = |sent: &[(S3Op, u64)]| sent.iter().map(|(_, n)| n).sum::<u64>();
    assert_eq!(gets(&after), gets(&before), "no request for the leases");
    assert_eq!(gets(&before), gets(&plain_cost), "as before");
    // The descriptor, then one head a shard (two shards), and no more.
    assert_eq!(after, [(S3Op::Get, 3)], "an index on node disks");
    let (_, hybrid) = sent(&r, || health.index_ebs("plain"));
    assert_eq!(hybrid, [(S3Op::Get, 3)], "a hybrid index");
    // The cluster scope reads only the leases the membership holds.
    let (_, cluster) = sent(&r, || {
        (
            health.nodes(),
            health.short_total(),
            health.members().map(|m| m.len()),
        )
    });
    assert!(cluster.is_empty(), "{cluster:?}");
}

// docs/specs/ebs-health AC-2, AC-3, AC-4
#[test]
fn the_route_colours_the_cluster_and_shows_presence_and_the_mode() {
    let r = rig();
    let body = |target: &str| String::from_utf8(get(&r, target).body).unwrap();
    let plain = body("/_cluster/health");
    assert!(plain.contains("\"status\":\"green\""), "{plain}");
    assert!(!plain.contains("ebs_indices"), "{plain}");
    let mut held = NodeLease::new("n1", "e1", "a", i64::MAX);
    held.ebs.held = named(3, &[]);
    held.ebs.waiting = named(1, &["u"]);
    r.fake.members.lock().unwrap().push(held);
    let yellow = body("/_cluster/health");
    assert!(yellow.contains("\"status\":\"yellow\""), "{yellow}");
    assert!(
        yellow.contains("\"ebs_indices_present\":true,\"ebs_indices_at_least\":3"),
        "{yellow}"
    );
    let mut lost = NodeLease::new("n2", "e2", "a", i64::MAX);
    lost.ebs.lost = named(1, &["u"]);
    r.fake.members.lock().unwrap().push(lost.clone());
    assert!(body("/_cluster/health").contains("\"status\":\"red\""));
    // An index on node disks shows its mode and its own colour.
    cluster_support::health_of(&r, "disks", &[(0, HeadRead::Owned { held: true })]);
    cluster_support::health_of(&r, "plain", &[(0, HeadRead::Owned { held: true })]);
    r.fake.ebs.lock().unwrap().insert(
        "disks".into(),
        IndexEbs {
            on_disks: true,
            status: Status::Yellow,
        },
    );
    let scoped = body("/_cluster/health/disks,plain?level=indices");
    assert!(
        scoped.contains("\"disks\":{\"status\":\"yellow\"")
            && scoped.contains("\"dormant_shards\":0,\"storage_mode\":\"ebs\"}"),
        "{scoped}"
    );
    assert!(
        scoped.contains("\"plain\":{\"status\":\"green\""),
        "{scoped}"
    );
    assert_eq!(scoped.matches("storage_mode").count(), 1, "{scoped}");
}
