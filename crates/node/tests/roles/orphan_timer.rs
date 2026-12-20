//! docs/specs/node-orphan-sweep: the node that the rendezvous names runs
//! the orphan-shard sweep on a timer, and no other node makes a request.

// ARITH: test arithmetic on counts and durations; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
#![cfg(feature = "writer")]

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, Emulator, S3Op, SliceSource};
use oss_format::{IndexRecord, NodeLease};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_meta::{DeleteMode, DescriptorStore};
use oss_node::writer::{LiveLeases, OrphanParts, OrphanTimer};

const U1: &str = "AAAAAAAAAAAAAAAAAAAAAA";
const U2: &str = "BBBBBBBBBBBBBBBBBBBBBB";

fn lease(id: &str) -> NodeLease {
    let mut lease = NodeLease::new(id, "e", "a", 0);
    lease.set_roles(["ingest".to_owned()]);
    lease
}

fn members(ids: &[&str]) -> Arc<[NodeLease]> {
    ids.iter().map(|id| lease(id)).collect()
}

/// The node of `ids` that sweeps.
fn sweeper(ids: &[&str]) -> String {
    let live = members(ids);
    oss_cluster::placement::reapers_for("orphan-sweep", live.iter(), 1)[0].to_owned()
}

struct Rig {
    store: Arc<Emulator>,
}

impl Rig {
    fn new() -> Self {
        let rig = Self {
            store: Arc::new(Emulator::new(64 << 20, 1)),
        };
        // a live index with a container, and an orphan with one
        let descriptors =
            DescriptorStore::new(rig.dyn_store(), "", DeleteMode::Tombstone).expect("descriptors");
        descriptors
            .create(&IndexRecord::new("live", U1, 1), 1, &mut vec![0u8; 1 << 16])
            .expect("created");
        rig.container(&format!("live#{U1}#0"));
        rig.container(&format!("gone#{U2}#0"));
        rig
    }

    fn dyn_store(&self) -> Arc<dyn BlobStore> {
        self.store.clone()
    }

    fn container(&self, name: &str) {
        let mut buf = [0u8; 64];
        self.store
            .put(
                &format!("segments/{name}/a"),
                &mut SliceSource::new(b"x"),
                &mut buf,
            )
            .expect("put");
    }

    fn exists(&self, name: &str) -> bool {
        let mut any = false;
        // LIST: the test's own look at what is left.
        self.store
            .list_prefix(&format!("segments/{name}/"), None, 10, &mut |_, _| {
                any = true;
            })
            .expect("list");
        any
    }

    fn requests(&self) -> u64 {
        [
            S3Op::Get,
            S3Op::GetRange,
            S3Op::Put,
            S3Op::List,
            S3Op::Delete,
        ]
        .into_iter()
        .map(|op| self.store.meter().count(op))
        .sum()
    }

    fn parts(&self, node: &str, slice: usize, dry_run: bool, pool: usize) -> OrphanParts {
        let now = Arc::new(AtomicI64::new(1_000));
        OrphanParts {
            store: self.dyn_store(),
            registers: oss_node::meta_registers::MetaRegisters::default(),
            base: String::new(),
            node_id: node.to_owned(),
            budget: MemoryBudget::new(
                &BudgetConfig::new(256 << 20)
                    .with_pool(Pool::RequestBodies, pool)
                    .expect("pool"),
            ),
            slice,
            every: Duration::from_millis(10),
            dry_run,
            clock: Arc::new(move || u64::try_from(now.load(Ordering::SeqCst)).unwrap_or(0)),
            buckets: None,
            bucket_grace_millis: 0,
            register_slice: 0,
            head_grace_millis: 0,
        }
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_budget_of_zero_starts_nothing() {
    let rig = Rig::new();
    let before = rig.requests();
    let live = Arc::new(LiveLeases::default());
    live.set(members(&["n1"]));
    assert!(OrphanTimer::spawn(rig.parts("n1", 0, false, 64 << 20), live.clone()).is_none());
    // The register walk's budget is on by default, and counts for nothing
    // while the shards' registers are in the bucket.
    let mut parts = rig.parts("n1", 0, false, 64 << 20);
    parts.register_slice = 200;
    assert!(OrphanTimer::spawn(parts, live).is_none());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.requests(), before);
    assert!(rig.exists(&format!("gone#{U2}#0")));
}

#[test]
fn the_named_node_deletes_an_orphan_and_leaves_a_live_index() {
    let rig = Rig::new();
    let ids = ["n1", "n2", "n3"];
    let named = sweeper(&ids);
    let live = Arc::new(LiveLeases::default());
    live.set(members(&ids));
    let _timer = OrphanTimer::spawn(rig.parts(&named, 100, false, 64 << 20), live).expect("on");
    until("the orphan is deleted", || {
        !rig.exists(&format!("gone#{U2}#0"))
    });
    assert!(rig.exists(&format!("live#{U1}#0")));
}

#[test]
fn a_node_the_rendezvous_does_not_name_makes_no_request() {
    let rig = Rig::new();
    let ids = ["n1", "n2", "n3"];
    let named = sweeper(&ids);
    let other = ids.iter().find(|id| **id != named).expect("another");
    let before = rig.requests();
    let live = Arc::new(LiveLeases::default());
    live.set(members(&ids));
    let _timer = OrphanTimer::spawn(rig.parts(other, 100, false, 64 << 20), live).expect("on");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.requests(), before);
    assert!(rig.exists(&format!("gone#{U2}#0")));
}

#[test]
fn a_dry_run_claims_the_cursor_and_deletes_nothing() {
    let rig = Rig::new();
    let live = Arc::new(LiveLeases::default());
    live.set(members(&["n1"]));
    let _timer = OrphanTimer::spawn(rig.parts("n1", 100, true, 64 << 20), live).expect("on");
    until("the cursor is claimed", || {
        let mut buf = [0u8; 256];
        rig.store
            .read_register("gc/orphan-sweep-cursor", &mut buf)
            .expect("read")
            .is_some()
    });
    assert!(rig.exists(&format!("gone#{U2}#0")));
    assert!(rig.exists(&format!("live#{U1}#0")));
}

#[test]
fn a_pool_without_room_makes_no_request() {
    let rig = Rig::new();
    let before = rig.requests();
    let live = Arc::new(LiveLeases::default());
    live.set(members(&["n1"]));
    let _timer = OrphanTimer::spawn(rig.parts("n1", 100, false, 4 << 10), live).expect("on");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.requests(), before);
    assert!(rig.exists(&format!("gone#{U2}#0")));
}

/// docs/specs/metadata-on-state/SPEC.md AC-41: with the shards' registers on
/// the state group, the named node walks them there with its own budget and
/// the bucket is not listed.
#[test]
fn with_the_commit_registers_on_the_group_the_walk_removes_an_orphan_there() {
    use oss_blob::state::{MemState, StateStore};
    let rig = Rig::new();
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    let registers = oss_node::meta_registers::MetaRegisters::catalog_in(Arc::clone(&state))
        .with_shards(Arc::clone(&state));
    registers
        .descriptors(rig.dyn_store(), "", DeleteMode::Tombstone)
        .expect("descriptors")
        .create(&IndexRecord::new("live", U1, 1), 1, &mut vec![0u8; 1 << 16])
        .expect("created");
    let live = format!("segments/live#{U1}#0/manifest");
    let gone = format!("segments/gone#{U2}#0/manifest");
    for key in [&live, &gone] {
        state.create(key, b"m").expect("register");
    }
    let held = |key: &str| state.read(key, &mut [0u8; 16]).expect("read").is_some();
    let leases = Arc::new(LiveLeases::default());
    leases.set(members(&["n1"]));
    let mut parts = rig.parts("n1", 100, false, 64 << 20);
    parts.registers = registers;
    parts.register_slice = 100;
    let timer = OrphanTimer::spawn(parts, leases).expect("started");
    until("the orphan's register is removed", || !held(&gone));
    drop(timer);
    assert!(held(&live));
    assert!(
        rig.exists(&format!("gone#{U2}#0")),
        "the bucket's containers are not walked"
    );
}

/// With the shards' registers on the group and only the container sweep's
/// budget set, neither walk runs: the bucket holds no container there.
#[test]
fn with_the_registers_on_the_group_the_container_budget_alone_walks_nothing() {
    use oss_blob::state::{MemState, MeteredState, StateCounts, StateOp, StateStore};
    let rig = Rig::new();
    let counts = Arc::new(StateCounts::new("group"));
    let state: Arc<dyn StateStore> = Arc::new(MeteredState::new(
        Arc::new(MemState::new(1 << 20)),
        Arc::clone(&counts),
    ));
    state
        .create(&format!("segments/gone#{U2}#0/manifest"), b"m")
        .expect("register");
    let registers = oss_node::meta_registers::MetaRegisters::catalog_in(Arc::clone(&state))
        .with_shards(Arc::clone(&state));
    let leases = Arc::new(LiveLeases::default());
    leases.set(members(&["n1"]));
    let mut parts = rig.parts("n1", 100, false, 64 << 20);
    parts.registers = registers;
    let before = rig.requests();
    let timer = OrphanTimer::spawn(parts, leases);
    std::thread::sleep(Duration::from_millis(150));
    drop(timer);
    assert_eq!(rig.requests(), before, "no bucket request");
    let calls: u64 = [StateOp::List, StateOp::Delete, StateOp::Swap]
        .into_iter()
        .map(|op| counts.count(op))
        .sum();
    assert_eq!(calls, 0, "no group walk");
    assert!(rig.exists(&format!("gone#{U2}#0")));
}
