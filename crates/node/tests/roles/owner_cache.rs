//! docs/specs/owner-cache: the owner of a shard is kept for one placement view.

#![cfg(feature = "writer")]

use std::sync::{Arc, Mutex};

use oss_cluster::placement::{ROLE_INGEST, ShardKey, owner};
use oss_format::NodeLease;
use oss_node::cluster_owner::{BulkSend, ClusterRoutes, IndexSource};
use oss_node::departed::Departed;
use oss_node::forward::ForwardError;
use oss_node::push_link::Leases;
use oss_node::writer::Routes;
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_writer::bulk::{IndexInfo, Owner};

struct View(Mutex<Arc<[NodeLease]>>);

impl Leases for View {
    fn current(&self) -> Arc<[NodeLease]> {
        Arc::clone(&self.0.lock().expect("lock"))
    }
}

struct Indexes;

impl IndexSource for Indexes {
    fn index(&self, _: &str) -> Option<IndexInfo> {
        None
    }
}

struct Nowhere;

impl BulkSend for Nowhere {
    fn bulk(&self, _: &str, _: &BulkRequest) -> Result<BulkResponse, ForwardError> {
        Err(ForwardError::NoPeer)
    }
}

fn index() -> IndexInfo {
    IndexInfo {
        name: "logs".into(),
        uuid: "u1".into(),
        shards: 64,
        layout: None,
        partition_size: 1,
        routing_shards: 64,
        routing_required: false,
        write_block: Default::default(),
        read_block: false,
        split_max_bytes: None,
        min_copies: None,
        spare: None,
        copy_gate: None,
        quorum_logged: false,
        caps: oss_format::EngineCaps::HYBRID,
        default_pipeline: None,
        final_pipeline: None,
        merge: Default::default(),
    }
}

fn lease(id: &str) -> NodeLease {
    let mut l = NodeLease::new(id, "eph", "127.0.0.1:9300", i64::MAX);
    l.set_roles([ROLE_INGEST.to_owned()]);
    l
}

fn fleet(ids: &[&str]) -> Arc<[NodeLease]> {
    ids.iter().map(|id| lease(id)).collect()
}

/// What placement over `ids` says, with `me` as this node.
fn expected(ids: &[&str], shard: u32, me: &str) -> Owner {
    let key = ShardKey::new("logs", i32::try_from(shard).unwrap());
    match owner(key, ids.iter().copied()) {
        Some(id) if id != me => Owner::Node(id.to_owned()),
        _ => Owner::Local,
    }
}

fn sweep(routes: &impl Routes, ids: &[&str], me: &str) {
    for shard in 0..64 {
        assert_eq!(
            routes.owner(&index(), shard),
            expected(ids, shard, me),
            "shard {shard}"
        );
    }
}

fn routes(view: &Arc<View>, departed: Option<Arc<Departed>>) -> impl Routes {
    struct Shared(Arc<View>);
    impl Leases for Shared {
        fn current(&self) -> Arc<[NodeLease]> {
            self.0.current()
        }
    }
    let routes = ClusterRoutes::new(Indexes, Shared(Arc::clone(view)), Nowhere, "n1");
    match departed {
        Some(d) => routes.with_departed(d),
        None => routes,
    }
}

const IDS: [&str; 3] = ["n1", "n2", "n3"];

// AC-1
#[test]
fn a_cached_owner_equals_the_placement_over_the_live_writers() {
    let view = Arc::new(View(Mutex::new(fleet(&IDS))));
    let routes = routes(&view, None);
    sweep(&routes, &IDS, "n1");
    // The second sweep is answered from the cache and says the same.
    sweep(&routes, &IDS, "n1");
}

// AC-3
#[test]
fn a_new_view_that_changes_the_owner_is_seen_by_the_next_lookup() {
    let view = Arc::new(View(Mutex::new(fleet(&IDS))));
    let routes = routes(&view, None);
    sweep(&routes, &IDS, "n1");
    let more = ["n1", "n2", "n3", "n4", "n5"];
    *view.0.lock().expect("lock") = fleet(&more);
    sweep(&routes, &more, "n1");
    let mut revoked: Vec<NodeLease> = fleet(&more).to_vec();
    revoked[1].revoked = true;
    *view.0.lock().expect("lock") = revoked.into();
    sweep(&routes, &["n1", "n3", "n4", "n5"], "n1");
}

// AC-4
#[test]
fn a_departed_process_takes_effect_at_once_and_the_cache_fills_again_after() {
    let view = Arc::new(View(Mutex::new(fleet(&IDS))));
    let departed = Arc::new(Departed::default());
    let routes = routes(&view, Some(Arc::clone(&departed)));
    sweep(&routes, &IDS, "n1");
    departed.mark("n2", "eph");
    sweep(&routes, &["n1", "n3"], "n1");
    // A process that is not the one marked is not left out.
    departed.mark("n3", "other-incarnation");
    sweep(&routes, &["n1", "n3"], "n1");
}
