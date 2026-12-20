//! docs/specs/ebs-accept EA-v-d: a drain keeps the sets of a shard on node
//! disks this node still writes (holders copy the writer's next commits
//! from them, and a successor keeps from them), and evacuates it as any
//! other once another node writes it.

// ARITH: test sizes and counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use super::*;

fn on_disks(generation: u64) -> Look {
    Look::Commit {
        term: 1,
        generation,
        files: files(2),
        on_disks: Some(Arc::from(vec!["c1".to_owned()])),
    }
}

/// Has `run`'s drain read whether this node writes `u1/0` from `writes`,
/// in turn, the last answer kept.
fn writing(run: &Run, answers: &[bool]) -> Arc<Mutex<VecDeque<bool>>> {
    let answers: Arc<Mutex<VecDeque<bool>>> =
        Arc::new(Mutex::new(answers.iter().copied().collect()));
    let read = Arc::clone(&answers);
    assert!(run.drain.set_writes(Box::new(move |uuid, number| {
        assert_eq!((uuid, number), ("u1", 0));
        let mut answers = read.lock().unwrap();
        if answers.len() > 1 {
            answers.pop_front().unwrap()
        } else {
            *answers.front().unwrap()
        }
    })));
    answers
}

#[test]
fn a_shard_on_node_disks_this_node_writes_waits_asks_nothing_and_keeps_its_sets() {
    let link = Link::confirming();
    let (run, held, commits) = one(vec![on_disks(5)], &link);
    held.keep("u1/0", (1, 6), files(3));
    let answers = writing(&run, &[true]);
    assert_eq!(
        run.drain.evacuate("u1/0", Some("logs")),
        Err(Waiting::Writer)
    );
    assert!(link.sent().is_empty(), "no holder asked");
    assert!(held.released().is_empty(), "its sets kept");
    assert_eq!(commits.reads.load(Ordering::SeqCst), 1, "one look");
    run.drain.walk(&held.held_shards());
    assert_eq!(
        commits.reads.load(Ordering::SeqCst),
        1,
        "the mode remembered"
    );
    let status = run.drain.status();
    assert_eq!(status.waiting.get(&Waiting::Writer), Some(&1));
    assert!(status.to_json(false).contains(r#""writer":1"#));
    // Another node writes it now: evacuated as any other.
    *answers.lock().unwrap() = VecDeque::from([false]);
    assert_eq!(run.drain.evacuate("u1/0", Some("logs")), Ok(()));
    assert_eq!(held.released(), ["u1/0"]);
    assert!(!link.sent().is_empty());
}

#[test]
fn a_shard_taken_to_write_while_it_was_asked_about_is_kept() {
    let link = Link::confirming();
    let (run, held, _) = one(vec![on_disks(5)], &link);
    writing(&run, &[false, true]);
    assert_eq!(
        run.drain.evacuate("u1/0", Some("logs")),
        Err(Waiting::Writer)
    );
    assert!(!link.sent().is_empty(), "asked before it was taken");
    assert!(held.released().is_empty());
}

#[test]
fn a_shard_this_node_does_not_write_costs_no_look_more_and_one_it_writes_one_at_most() {
    for (look, writes) in [(on_disks(5), false), (commit(1, 5), true)] {
        let link = Link::confirming();
        let (run, held, commits) = one(vec![look.clone()], &link);
        writing(&run, &[writes]);
        assert_eq!(run.drain.evacuate("u1/0", Some("logs")), Ok(()), "{look:?}");
        assert_eq!(held.released(), ["u1/0"]);
        let reads = commits.reads.load(Ordering::SeqCst);
        // Its own two looks, and one more for the mode of an index this
        // node writes, remembered.
        assert_eq!(reads, if writes { 3 } else { 2 }, "{look:?}");
    }
}
