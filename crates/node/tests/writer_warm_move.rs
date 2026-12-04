//! docs/specs/placement-warm-move: a holder that hands a busy shard to a
//! node that prepared it moves it warm, writes racing the move land once,
//! and a refused or failed prepare leaves the shard where it is.

// ARITH: test arithmetic on counts and terms; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "hand_back_support/mod.rs"]
mod hand_back;
#[path = "writer_warm_move/pair.rs"]
mod pair;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use hand_back::support::*;
use hand_back::*;
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_cluster::heads::shard_head_key;
use oss_format::ShardHead;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::descriptor_routes::DescriptorRoutes;
use oss_node::writer::{CommitSink, PrepareOutcome, Routes, Takeover, WriterRole};
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned};
use pair::{Answer, pair};

#[test]
fn a_prepared_shard_moves_warm_with_one_head_swap_and_keeps_every_write() {
    let p = pair(Answer::Role);
    // The holder's word is lost: the first write opens the shard.
    p.tell.store(false, Ordering::Relaxed);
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

/// A commit sink that pushes every shard to node-3 and node-4, and keeps
/// the readers it is told hold a shard.
#[derive(Default)]
struct Readers(Mutex<Vec<(String, u32, String)>>);

impl CommitSink for Readers {
    fn published(&self, _: &str, _: &str, _: u32, _: &[u8], _: bool) {}

    fn open_readers(&self, _: &str, _: u32) -> Vec<String> {
        vec!["node-3".into(), "node-4".into()]
    }

    fn holds(&self, index: &str, shard: u32, reader: &str) {
        self.0
            .lock()
            .expect("lock")
            .push((index.to_owned(), shard, reader.to_owned()));
    }
}

#[test]
fn a_prepare_names_the_readers_the_holder_pushes_the_shard_to() {
    let p = pair(Answer::Role);
    assert!(p.one.role.set_commit_sink(Arc::new(Readers::default())));
    assert_eq!(p.pass(), 1);
    assert_eq!(*p.readers.lock().expect("lock"), ["node-3", "node-4"]);
}

#[test]
fn a_holder_with_no_commit_sink_names_no_readers() {
    let p = pair(Answer::Role);
    assert_eq!(p.pass(), 1);
    assert!(p.readers.lock().expect("lock").is_empty());
}

#[test]
fn note_readers_counts_each_reader_in_the_commit_sink_and_without_one_none() {
    let p = pair(Answer::Role);
    let two = Arc::new(Readers::default());
    assert!(
        p.two
            .role
            .set_commit_sink(Arc::clone(&two) as Arc<dyn CommitSink>)
    );
    p.two.role.note_readers(&p.name, 0, ["node-3", "node-1"]);
    assert_eq!(
        *two.0.lock().expect("lock"),
        [
            (p.name.clone(), 0, "node-3".to_owned()),
            (p.name.clone(), 0, "node-1".to_owned())
        ]
    );
    // A role with no sink keeps none, and does not fail.
    p.one.role.note_readers(&p.name, 0, ["node-3"]);
}

#[test]
fn a_shard_moved_warm_is_open_on_its_new_owner_before_any_write_reaches_it() {
    let p = pair(Answer::Role);
    let term = p.term();
    assert_eq!(p.pass(), 1);
    assert!(p.two.role.held(&p.uuid(), 0), "opened on the holder's word");
    {
        use oss_transport::actions::held::Place;
        assert_eq!(
            p.one.role.place_of(&p.uuid(), 0),
            Place::Moved("node-2".into())
        );
        assert_eq!(p.two.role.place_of(&p.uuid(), 0), Place::Held);
    }
    assert_eq!(p.two.role.transfer_opens(), (1, 0), "from its standby");
    assert_eq!(p.term(), term + 1, "and no swap at the open");
    assert_eq!(p.pool.in_use(Pool::OpenIndexes), 0, "the standby is spent");
    assert!(matches!(
        write_in(&p.one.role, &p.name, "1"),
        ItemResult::Written { .. }
    ));
    assert_eq!(p.two.role.transfer_opens(), (1, 0), "opened once");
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
        // Writers run until the head has moved and then a few writes more, so
        // some land before the move and some after however the threads are
        // scheduled; the move waits for the first write. At least 41 per
        // worker makes every run include IDs beyond 39.
        let (written, moved_flag) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let (role, name) = (Arc::clone(&p.one.role), p.name.clone());
                let (written, moved_flag) = (Arc::clone(&written), Arc::clone(&moved_flag));
                std::thread::spawn(move || {
                    let mut out = Vec::new();
                    let mut after = 0;
                    while (after < 5 || out.len() < 41) && out.len() < 4000 {
                        if moved_flag.load(Ordering::Relaxed) {
                            after += 1;
                        }
                        let id = format!("w{w}-{}", out.len());
                        let result = write_in(&role, &name, &id);
                        out.push((id, result));
                        written.fetch_add(1, Ordering::Relaxed);
                    }
                    out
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
        while written.load(Ordering::Relaxed) == 0 {
            std::thread::yield_now();
        }
        let mut moved = 0;
        for _ in 0..200 {
            moved += p.pass();
            if moved > 0 {
                break;
            }
        }
        moved_flag.store(true, Ordering::Relaxed);
        let results: Vec<(String, ItemResult)> = writers
            .into_iter()
            .flat_map(|w| w.join().expect("writer"))
            .collect();
        stop.store(true, Ordering::Relaxed);
        refresher.join().expect("refresher");
        assert_eq!(moved, 1, "depth {depth}: the shard moved");
        assert_eq!(p.two.role.transfer_opens(), (1, 0), "depth {depth}: warm");
        let (mut here, mut there) = (Vec::new(), Vec::new());
        for (_, r) in &results {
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
        let found = results
            .iter()
            .filter(|(id, _)| {
                p.two
                    .role
                    .get(&p.info(), 0, id, true)
                    .expect("reads")
                    .is_some()
            })
            .count();
        assert_eq!(
            found,
            results.len(),
            "depth {depth}: every acknowledged write"
        );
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
    // The holder's word is lost: a reader's ask is the first to reach it.
    p.tell.store(false, Ordering::Relaxed);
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
