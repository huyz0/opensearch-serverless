//! docs/specs/placement-warm-move: a holder that hands a busy shard to a
//! node that prepared it moves it warm, writes racing the move land once,
//! and a refused or failed prepare leaves the shard where it is.

// ARITH: test arithmetic on counts and terms; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "hand_back_support/mod.rs"]
mod hand_back;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use hand_back::support::*;
use hand_back::*;
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_cluster::heads::shard_head_key;
use oss_format::ShardHead;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::descriptor_routes::DescriptorRoutes;
use oss_node::writer::{PrepareOutcome, Routes, Takeover, WriterRole};
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned};

/// How node-2 answers a prepare.
#[derive(Clone, Copy)]
enum Answer {
    /// As its role answers.
    Role,
    Refuse,
    Fail,
}

/// Routes whose placement gives every shard to node-2 once `placed` is set,
/// whose forward applies a group on node-2's role, and whose prepare asks
/// node-2's role, or refuses, or fails, as `answer` says.
struct Warm {
    inner: DescriptorRoutes,
    two: Arc<OnceLock<Arc<WriterRole>>>,
    forwarded: Arc<AtomicUsize>,
    placed: Arc<AtomicBool>,
    answer: Answer,
    /// node-1's role, and a write it takes before node-2 is asked: one
    /// landing between the holder's first publish and its quiesce.
    one: Arc<OnceLock<Arc<WriterRole>>>,
    write_first: Arc<AtomicBool>,
    /// Set: the answer of the next PUT after node-2 prepares (the head's
    /// transfer, when nothing is owed) is lost after it lands.
    lose_transfer: Arc<AtomicBool>,
    store: Arc<Emulator>,
}

impl Routes for Warm {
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

    fn prepare_remote(
        &self,
        node: &str,
        index: (&str, &str),
        shard: u32,
        term: i64,
        generation: i64,
    ) -> PrepareOutcome {
        assert_eq!(node, "node-2");
        if self.write_first.swap(false, Ordering::Relaxed) {
            let one = self.one.get().expect("node-1 is up");
            assert!(matches!(
                write_in(one, index.0, "between"),
                ItemResult::Written { .. }
            ));
        }
        let answer = match self.answer {
            Answer::Role => match self
                .two
                .get()
                .expect("node-2 is up")
                .prepare(index, shard, term, generation)
            {
                Ok(id) => PrepareOutcome::Ready(id),
                Err(why) => PrepareOutcome::Refused(why),
            },
            Answer::Refuse => PrepareOutcome::Refused("no room".into()),
            Answer::Fail => PrepareOutcome::Failed("timed out".into()),
        };
        if self.lose_transfer.swap(false, Ordering::Relaxed) {
            self.store.lose_response_next(S3Op::Put, 1);
        }
        answer
    }
}

struct Pair {
    c: Cluster,
    one: Node,
    two: Node,
    forwarded: Arc<AtomicUsize>,
    pool: MemoryBudget,
    name: String,
    write_first: Arc<AtomicBool>,
    lose_transfer: Arc<AtomicBool>,
}

impl Pair {
    fn uuid(&self) -> String {
        format!("u{}", self.name)
    }

    fn info(&self) -> IndexInfo {
        self.one.role.index_info(&self.name).expect("the index")
    }

    fn term(&self) -> i64 {
        let mut buf = vec![0u8; 1 << 16];
        let read = self
            .c
            .store
            .read_register(&shard_head_key("", &self.name, 0), &mut buf)
            .expect("reads")
            .expect("a head");
        ShardHead::parse(&buf[..read.len]).expect("parses").term
    }

    fn pass(&self) -> usize {
        self.one
            .role
            .hand_back(&fleet(&[member("node-2", 0, 0)]), 0, 0, "node-1")
    }
}

/// node-1 holding one index placed on node-2, written once, and node-2
/// beside it, its standbys charged to a pool, answering prepares as
/// `answer` says.
fn pair(answer: Answer) -> Pair {
    let name = placed_on("node-2", 1).remove(0);
    let c = cluster();
    create(&c, &name, &format!("u{name}"));
    let two_slot = Arc::new(OnceLock::new());
    let forwarded = Arc::new(AtomicUsize::new(0));
    let placed = Arc::new(AtomicBool::new(false));
    let one_slot = Arc::new(OnceLock::new());
    let write_first = Arc::new(AtomicBool::new(false));
    let store: Arc<dyn BlobStore> = c.store.clone();
    let (slot, count, flag) = (
        Arc::clone(&two_slot),
        Arc::clone(&forwarded),
        Arc::clone(&placed),
    );
    let (one_at, first) = (Arc::clone(&one_slot), Arc::clone(&write_first));
    let lose_transfer = Arc::new(AtomicBool::new(false));
    let (lose, emulator) = (Arc::clone(&lose_transfer), Arc::clone(&c.store));
    let one = node_routed(
        &c,
        "node-1",
        1,
        false,
        Some(Takeover::from_leases(store, "", "node-1", 1, 1 << 20)),
        move |inner| {
            Arc::new(Warm {
                inner,
                two: slot,
                forwarded: count,
                placed: flag,
                answer,
                one: one_at,
                write_first: first,
                lose_transfer: lose,
                store: emulator,
            })
        },
    );
    one.role.set_hand_back(true);
    one_slot.set(Arc::clone(&one.role)).ok();
    assert!(matches!(
        write_in(&one.role, &name, "0"),
        ItemResult::Written { .. }
    ));
    placed.store(true, Ordering::Relaxed);
    let store: Arc<dyn BlobStore> = c.store.clone();
    let two = node(
        &c,
        "node-2",
        1,
        false,
        Some(Takeover::from_leases(store, "", "node-2", 1, 1 << 20)),
    );
    let pool = MemoryBudget::new(
        &BudgetConfig::new(1 << 30)
            .with_pool(Pool::OpenIndexes, 64 << 20)
            .expect("fits"),
    );
    two.role.set_standby_budget(&pool);
    two_slot.set(Arc::clone(&two.role)).ok();
    Pair {
        c,
        one,
        two,
        forwarded,
        pool,
        name,
        write_first,
        lose_transfer,
    }
}

#[test]
fn a_prepared_shard_moves_warm_with_one_head_swap_and_keeps_every_write() {
    let p = pair(Answer::Role);
    let term = p.term();
    assert_eq!(p.pass(), 1);
    assert_eq!(head_owner(&p.c, &p.name).as_deref(), Some("node-2"));
    assert_eq!(p.term(), term + 1, "handed over in one swap");
    assert!(!p.one.role.held(&p.uuid(), 0));
    // The first write node-2 is sent opens the shard from its standby.
    assert!(matches!(
        write_in(&p.one.role, &p.name, "1"),
        ItemResult::Written { .. }
    ));
    assert_eq!(p.two.role.transfer_opens(), (1, 0), "warm");
    assert_eq!(p.term(), term + 1, "and no swap at the open");
    assert_eq!(p.pool.in_use(Pool::OpenIndexes), 0, "the standby is spent");
    p.two.role.refresh(&p.info(), 0).expect("publishes");
    for id in ["0", "1"] {
        assert!(
            p.two
                .role
                .get(&p.info(), 0, id, true)
                .expect("reads")
                .is_some(),
            "{id}"
        );
    }
}

#[test]
fn a_refused_or_failed_prepare_leaves_the_shard_where_it_is_this_pass() {
    for answer in [Answer::Refuse, Answer::Fail] {
        let p = pair(answer);
        let term = p.term();
        assert_eq!(p.pass(), 0);
        assert!(p.one.role.held(&p.uuid(), 0));
        assert_eq!(head_owner(&p.c, &p.name).as_deref(), Some("node-1"));
        assert_eq!(p.term(), term);
        assert!(matches!(
            write_in(&p.one.role, &p.name, "1"),
            ItemResult::Written { .. }
        ));
        assert_eq!(p.forwarded.load(Ordering::Relaxed), 0, "written here");
    }
}

#[test]
fn writes_refreshes_and_timer_passes_racing_a_warm_move_land_once_and_none_is_lost() {
    for depth in [1usize, 8] {
        let p = pair(Answer::Role);
        p.one.role.set_pipeline_depth(depth);
        let stop = Arc::new(AtomicBool::new(false));
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let (role, name) = (Arc::clone(&p.one.role), p.name.clone());
                std::thread::spawn(move || {
                    (0..40)
                        .map(|i| write_in(&role, &name, &format!("w{w}-{i}")))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        // Refreshes and the publish timer's passes race the move: none may
        // write a commit after the head moves, or node-2's adoption is lost.
        let refresher = {
            let (role, info, uuid, stop) = (
                Arc::clone(&p.one.role),
                p.info(),
                p.uuid(),
                Arc::clone(&stop),
            );
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) && role.held(&uuid, 0) {
                    let _ = role.refresh(&info, 0);
                    // The publish timer's pass, as the node's timer runs it.
                    let _ = role.publish_due();
                }
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(5));
        let mut moved = 0;
        for _ in 0..200 {
            moved += p.pass();
            if moved > 0 {
                break;
            }
        }
        let results: Vec<ItemResult> = writers
            .into_iter()
            .flat_map(|w| w.join().expect("writer"))
            .collect();
        stop.store(true, Ordering::Relaxed);
        refresher.join().expect("refresher");
        assert_eq!(moved, 1, "depth {depth}: the shard moved");
        assert_eq!(p.two.role.transfer_opens(), (1, 0), "depth {depth}: warm");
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
        assert_eq!(here.len() + there.len(), 160, "depth {depth}");
        assert!(
            !here.is_empty() && !there.is_empty(),
            "depth {depth}: {} here, {} there",
            here.len(),
            there.len()
        );
        assert_eq!(p.forwarded.load(Ordering::Relaxed), there.len());
        let last_here = here.iter().copied().max().unwrap_or(0);
        assert!(
            there.iter().all(|s| *s > last_here),
            "depth {depth}: node-2 reused a sequence number node-1 acknowledged"
        );
        // node-2's adoption held: it publishes over the commit node-1 left.
        p.two.role.refresh(&p.info(), 0).expect("publishes");
        assert!(p.two.role.held(&p.uuid(), 0), "depth {depth}");
        let found = (0..4)
            .flat_map(|w| (0..40).map(move |i| format!("w{w}-{i}")))
            .filter(|id| {
                p.two
                    .role
                    .get(&p.info(), 0, id, true)
                    .expect("reads")
                    .is_some()
            })
            .count();
        assert_eq!(found, 160, "depth {depth}: every acknowledged write");
    }
}

#[test]
fn a_warm_move_costs_what_the_table_says() {
    use oss_testkit::budget;
    let p = pair(Answer::Role);
    let lists = p.c.store.meter().count(S3Op::List);
    let before = requests(&p.c);
    assert_eq!(p.pass(), 1);
    budget::check(
        "placement.hand_back.warm.move.requests",
        requests(&p.c) - before,
        "publish, the new owner's standby, head transfer",
    );
    let before = requests(&p.c);
    assert!(matches!(
        write_in(&p.one.role, &p.name, "2"),
        ItemResult::Written { .. }
    ));
    budget::check(
        "placement.hand_back.warm.taker.requests",
        requests(&p.c) - before,
        "the new owner's open from its standby and its first write",
    );
    budget::check(
        "placement.hand_back.warm.lists",
        p.c.store.meter().count(S3Op::List) - lists,
        "LISTs on either side",
    );
}

#[test]
fn a_warm_move_of_a_shard_written_during_its_prepare_costs_what_the_table_says() {
    use oss_testkit::budget;
    let p = pair(Answer::Role);
    p.write_first.store(true, Ordering::Relaxed);
    let before = requests(&p.c);
    assert_eq!(p.pass(), 1);
    budget::check(
        "placement.hand_back.warm.delta.move.requests",
        requests(&p.c) - before,
        "two publishes, the standby, a write and the head transfer",
    );
    let before = requests(&p.c);
    assert!(matches!(
        write_in(&p.one.role, &p.name, "2"),
        ItemResult::Written { .. }
    ));
    budget::check(
        "placement.hand_back.warm.delta.taker.requests",
        requests(&p.c) - before,
        "the open fetching the delta, and the first write",
    );
    assert_eq!(p.two.role.transfer_opens(), (1, 0), "warm");
    p.two.role.refresh(&p.info(), 0).expect("publishes");
    assert!(
        p.two
            .role
            .get(&p.info(), 0, "between", true)
            .expect("reads")
            .is_some()
    );
}

#[test]
fn a_transfer_whose_answer_is_lost_sleeps_the_shard_and_its_next_write_reaches_the_new_owner() {
    let p = pair(Answer::Role);
    // The unquiesced publish leaves nothing owed, so the next PUT after the
    // prepare is the head's swap.
    assert!(matches!(
        write_in(&p.one.role, &p.name, "1"),
        ItemResult::Written { .. }
    ));
    p.one.role.refresh(&p.info(), 0).expect("publishes");
    let term = p.term();
    p.lose_transfer.store(true, Ordering::Relaxed);
    assert_eq!(p.pass(), 0, "an answer lost is no move counted");
    assert!(!p.one.role.held(&p.uuid(), 0), "let go, asleep");
    assert_eq!(
        head_owner(&p.c, &p.name).as_deref(),
        Some("node-2"),
        "it landed"
    );
    assert_eq!(p.term(), term + 1);
    // node-1's next write wakes the shard, finds node-2 holding it, and
    // goes there; node-2 opens it as handed over, with no swap.
    let next = write_in(&p.one.role, &p.name, "2");
    assert!(matches!(next, ItemResult::Written { .. }), "{next:?}");
    assert_eq!(p.term(), term + 1, "nobody took it back");
    assert_eq!(p.two.role.transfer_opens(), (1, 0));
}

#[test]
fn a_shard_handed_over_is_opened_at_a_readers_ask_with_no_write() {
    let p = pair(Answer::Role);
    let term = p.term();
    assert_eq!(p.pass(), 1);
    assert!(!p.two.role.held(&p.uuid(), 0), "nothing written to it yet");
    let info = p.info();
    let before = requests(&p.c);
    assert!(p.two.role.hold_handed(&info, 0));
    oss_testkit::budget::check(
        "placement.hand_back.warm.ask.requests",
        requests(&p.c) - before,
        "the new owner's open from its standby at a reader's ask",
    );
    assert!(p.two.role.held(&p.uuid(), 0));
    assert_eq!(p.two.role.transfer_opens(), (1, 0), "warm");
    assert_eq!(p.term(), term + 1, "no swap at the open");
}

#[test]
fn a_shard_prepared_but_not_handed_over_is_not_taken_at_a_readers_ask() {
    let p = pair(Answer::Role);
    let term = p.term();
    let info = p.info();
    // A shard never prepared here is not even read for.
    let before = requests(&p.c);
    assert!(!p.two.role.hold_handed(&info, 0));
    assert_eq!(requests(&p.c), before);
    p.two
        .role
        .prepare((&p.name, &p.uuid()), 0, term, 1)
        .expect("prepared");
    let before = requests(&p.c);
    assert!(!p.two.role.hold_handed(&info, 0));
    assert_eq!(requests(&p.c) - before, 1, "one head read");
    assert!(!p.two.role.held(&p.uuid(), 0));
    assert_eq!(head_owner(&p.c, &p.name).as_deref(), Some("node-1"));
    assert_eq!(p.term(), term, "the head is not taken");
}
