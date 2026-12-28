//! docs/specs/placement-hand-back: writes racing a hand back, and a group
//! forwarded back to the node that handed its shard on.

// ARITH: test arithmetic on counts; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "hand_back_support/mod.rs"]
mod hand_back;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use hand_back::support::*;
use hand_back::*;
use oss_blob::BlobStore;
use oss_node::descriptor_routes::DescriptorRoutes;
use oss_node::writer::{NOT_OWNER, Routes, Takeover, WriterRole};
use oss_writer::bulk::{Action, IndexInfo, ItemResult, Kind, Op, Owner, Planned};
use oss_writer::index::Expect;

/// Routes whose placement gives every shard to node-2, and whose forward
/// applies the group on node-2's role, once it is set, as its transport
/// handler would.
struct ToTwo {
    inner: DescriptorRoutes,
    two: Arc<OnceLock<Arc<WriterRole>>>,
    forwarded: Arc<AtomicUsize>,
    /// Until set, placement says here, so node-1 takes the shard first.
    placed: Arc<AtomicBool>,
}

impl Routes for ToTwo {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        self.inner.index(name)
    }

    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        if self.placed.load(Ordering::Relaxed) {
            Owner::Node("node-2".into())
        } else {
            Owner::Local
        }
    }

    fn forward(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult> {
        assert_eq!(node, "node-2");
        self.forwarded.fetch_add(group.len(), Ordering::Relaxed);
        self.two
            .get()
            .expect("node-2 is up")
            .apply_group(index, shard, group)
    }
}

/// An index operation on `index` with the id `id`.
fn op_in(index: &str, id: &str) -> Op {
    Op {
        action: Action {
            kind: Kind::Index,
            index: Some(index.into()),
            id: Some(id.into()),
            routing: None,
            create: false,
            expect: Expect::default(),
            pipeline: None,
            require_alias: false,
            migration: None,
        },
        source: b"{\"n\":1}".to_vec(),
    }
}

/// node-1 over the one index `name`, written once, routed by [`ToTwo`],
/// and node-2 beside it on the same store; with the forwarded item count.
fn pair(name: &str) -> (Cluster, Node, Node, Arc<AtomicUsize>) {
    let c = cluster();
    create(&c, name, &format!("u{name}"));
    let two_slot = Arc::new(OnceLock::new());
    let forwarded = Arc::new(AtomicUsize::new(0));
    let store: Arc<dyn BlobStore> = c.store.clone();
    let placed = Arc::new(AtomicBool::new(false));
    let (slot, count, flag) = (
        Arc::clone(&two_slot),
        Arc::clone(&forwarded),
        Arc::clone(&placed),
    );
    let one = node_routed(
        &c,
        "node-1",
        1,
        false,
        Some(Takeover::from_leases(
            &oss_node::meta_registers::MetaRegisters::default(),
            store,
            "",
            "node-1",
            1,
            1 << 20,
        )),
        move |inner| {
            Arc::new(ToTwo {
                inner,
                two: slot,
                forwarded: count,
                placed: flag,
            })
        },
    );
    one.role.set_hand_back(true);
    assert!(matches!(
        write_in(&one.role, name, "0"),
        ItemResult::Written { .. }
    ));
    placed.store(true, Ordering::Relaxed);
    let store: Arc<dyn BlobStore> = c.store.clone();
    let two = node(
        &c,
        "node-2",
        1,
        false,
        Some(Takeover::from_leases(
            &oss_node::meta_registers::MetaRegisters::default(),
            store,
            "",
            "node-2",
            1,
            1 << 20,
        )),
    );
    two_slot.set(Arc::clone(&two.role)).ok();
    (c, one, two, forwarded)
}

#[test]
fn a_group_forwarded_back_to_the_old_holder_is_refused_naming_the_new_owner() {
    let names = placed_on("node-2", 1);
    let (c, one, _two, _) = pair(&names[0]);
    assert_eq!(
        one.role
            .hand_back(&fleet(&[member("node-2", 0, 0)]), 0, 0, "node-1"),
        1
    );
    let mut info = info();
    info.name = names[0].clone();
    info.uuid = format!("u{}", names[0]);
    let op = op_in(&names[0], "9");
    let group = [Planned {
        position: 0,
        op: &op,
        id: "9",
    }];
    let results = one.role.apply_group(&info, 0, &group);
    match &results[0] {
        ItemResult::Failed { status, error } => {
            assert_eq!(*status, 503);
            assert_eq!(error.kind(), NOT_OWNER);
            assert!(error.reason().contains("node-2"), "{}", error.reason());
        }
        other => panic!("{other:?}"),
    }
    assert!(!one.role.held(&format!("u{}", names[0]), 0));
    assert_eq!(head_owner(&c, &names[0]), None, "not taken back");
}

/// The most writes one racing writer makes: the move is seen long before.
const MAX_WRITES: usize = 2_000;

#[test]
fn writes_racing_a_hand_back_land_once_and_none_is_lost() {
    for depth in [1usize, 8] {
        let names = placed_on("node-2", 1);
        let (c, one, two, forwarded) = pair(&names[0]);
        one.role.set_pipeline_depth(depth);
        let role = Arc::clone(&one.role);
        let name = names[0].clone();
        // Writers run until the move is seen and ten more writes each land
        // after it, so the move always lands while they run, however fast
        // a build writes.
        let (landed, seen) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let (role, name) = (Arc::clone(&role), name.clone());
                let (landed, seen) = (Arc::clone(&landed), Arc::clone(&seen));
                std::thread::spawn(move || {
                    let mut out = Vec::new();
                    let mut after = 0;
                    for i in 0..MAX_WRITES {
                        if seen.load(Ordering::Acquire) {
                            after += 1;
                            if after > 10 {
                                break;
                            }
                        }
                        out.push(write_in(&role, &name, &format!("w{w}-{i}")));
                        landed.fetch_add(1, Ordering::Release);
                    }
                    out
                })
            })
            .collect();
        while landed.load(Ordering::Acquire) < 8 {
            std::thread::yield_now();
        }
        let members = fleet(&[member("node-2", 0, 0)]);
        let mut moved = 0;
        for now in 0..200 {
            moved += one.role.hand_back(&members, now, 0, "node-1");
            if moved > 0 {
                break;
            }
        }
        seen.store(true, Ordering::Release);
        let results: Vec<ItemResult> = writers
            .into_iter()
            .flat_map(|w| w.join().expect("writer"))
            .collect();
        assert_eq!(moved, 1, "depth {depth}: the shard moved");
        let (mut here, mut there) = (Vec::new(), Vec::new());
        for r in &results {
            match r {
                ItemResult::Written { written, .. } if written.primary_term == 1 => {
                    here.push(written.seq_no);
                }
                ItemResult::Written { written, .. } => there.push(written.seq_no),
                other => panic!("depth {depth}: {other:?}"),
            }
        }
        assert_eq!(here.len() + there.len(), results.len(), "depth {depth}");
        assert!(
            results.len() < 4 * MAX_WRITES,
            "depth {depth}: the writers saw the move"
        );
        // The move lands while the writers run: a busy shard lets it in.
        assert!(
            !here.is_empty() && !there.is_empty(),
            "depth {depth}: {} here, {} there",
            here.len(),
            there.len()
        );
        assert_eq!(
            forwarded.load(Ordering::Relaxed),
            there.len(),
            "depth {depth}"
        );
        // Every write node-1 acknowledged is in what node-2 opened: node-2's
        // sequence numbers start past them, so none was applied after the
        // publish the move made.
        let last_here = here.iter().copied().max().unwrap_or(0);
        assert!(
            there.iter().all(|s| *s > last_here),
            "depth {depth}: node-2 reused a sequence number node-1 acknowledged"
        );
        assert!(two.role.held(&format!("u{}", names[0]), 0));
        assert_eq!(
            head_owner(&c, &names[0]).as_deref(),
            Some("node-2"),
            "depth {depth}"
        );
    }
}
