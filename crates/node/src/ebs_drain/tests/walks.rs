//! docs/specs/ebs-drain AC-5 and AC-9: the barrier, waiting shards,
//! backoff, stopping and the final reconcile.

// ARITH: test sizes and counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use super::*;

// docs/specs/ebs-drain AC-5
#[test]
fn ac5_nothing_is_read_before_confirmations_are_quiet_for_the_barrier() {
    let link = Link::confirming();
    let held = FakeHeld::with(&[("u1/0", Some("logs"))]);
    let commits = FakeCommits::with(&[("u1", vec![commit(1, 5)])]);
    let quiet = FakeQuiet::after(&[
        None,
        Some(Duration::from_secs(10)),
        Some(BARRIER - Duration::from_millis(500)),
        Some(BARRIER),
    ]);
    let run = drain(&held, quiet, &commits, &Arc::default(), &link, (2, 2), true);
    run.drain.run();
    assert_eq!(
        *run.slept.lock().unwrap(),
        [
            crate::ebs_drain::POLL,
            crate::ebs_drain::POLL,
            Duration::from_millis(500)
        ],
        "polled until quiet for the barrier"
    );
    assert_eq!(run.drain.status().phase, Phase::Drained);
    assert_eq!(held.released(), ["u1/0"]);

    // Stopped during the barrier: nothing read, nothing released.
    let held = FakeHeld::with(&[("u1/0", Some("logs"))]);
    let commits = FakeCommits::with(&[("u1", vec![commit(1, 5)])]);
    let run = drain(
        &held,
        FakeQuiet::after(&[None]),
        &commits,
        &Arc::default(),
        &link,
        (2, 2),
        true,
    );
    let stopper = Arc::clone(&run.drain);
    let slept = Arc::clone(&run.slept);
    let handle = std::thread::spawn(move || stopper.run());
    while slept.lock().unwrap().is_empty() {
        std::thread::yield_now();
    }
    run.drain.stop();
    handle.join().unwrap();
    assert_eq!(run.drain.status().phase, Phase::Stopped);
    assert_eq!(commits.reads.load(Ordering::SeqCst), 0);
    assert!(held.released().is_empty());
}

// docs/specs/ebs-drain AC-9
#[test]
fn ac9_waiting_shards_keep_their_pins_and_the_record_is_reconciled_once_at_the_end() {
    let link = Link::confirming();
    let held = FakeHeld::with(&[
        ("u1/0", Some("logs")),
        ("u2/0", Some("logs")),
        ("u3/0", None),
        ("u4/0", Some("logs")),
        ("u5/0", Some("logs")),
    ]);
    let commits = FakeCommits::with(&[
        ("u1", vec![commit(1, 5)]),
        ("u2", vec![Look::Gone]),
        ("u4", vec![Look::Wait(Waiting::Bucket), commit(1, 5)]),
        (
            "u5",
            vec![
                Look::Wait(Waiting::Restoring),
                Look::Wait(Waiting::Error),
                Look::Gone,
            ],
        ),
    ]);
    let record = Arc::new(FakeRecord::default());
    record.results.lock().unwrap().push_back(false);
    let run = drain(
        &held,
        FakeQuiet::quiet(),
        &commits,
        &record,
        &link,
        (2, 2),
        true,
    );
    let drain = Arc::clone(&run.drain);
    // Walk by walk: the first lets go u1 (copies) and u2 (gone, no ask).
    assert_eq!(drain.walk(&held.held_shards()), 2);
    let status = drain.status();
    assert_eq!(status.held, 5);
    assert_eq!(status.released, 2);
    assert_eq!(
        status.waiting,
        BTreeMap::from([
            (Waiting::Bucket, 1),
            (Waiting::UnknownIndex, 1),
            (Waiting::Restoring, 1)
        ])
    );
    assert_eq!(status.last_progress_at, NOW);
    assert_eq!(link.keys(), [(1, 5)], "a gone shard asks nothing");
    assert_eq!(record.calls.load(Ordering::SeqCst), 0);
    // The shard with no name never goes: the drain does not end.
    assert_eq!(drain.walk(&held.held_shards()), 1);
    assert_eq!(drain.walk(&held.held_shards()), 1);
    let mut released = held.released();
    released.sort();
    assert_eq!(released, ["u1/0", "u2/0", "u4/0", "u5/0"]);
    assert_eq!(drain.walk(&held.held_shards()), 0);
    assert_eq!(
        drain.status().waiting,
        BTreeMap::from([(Waiting::UnknownIndex, 1)])
    );

    // Once nothing is held, the record is reconciled, again until it is.
    held.shards.lock().unwrap().clear();
    drain.run();
    assert_eq!(record.calls.load(Ordering::SeqCst), 2);
    let mut seen = record.seen.lock().unwrap().clone();
    seen.sort();
    assert_eq!(
        seen,
        ["u1/0", "u2/0", "u4/0", "u5/0"],
        "what the drain let go"
    );
    let status = drain.status();
    assert_eq!(status.phase, Phase::Drained);
    assert_eq!(
        (status.held, status.waiting.len()),
        (0, 0),
        "live, not the last walk's"
    );
    assert_eq!(*run.slept.lock().unwrap(), [crate::ebs_drain::WAIT_FIRST]);
}

// docs/specs/ebs-drain AC-9
#[test]
fn ac9_walks_that_let_nothing_go_back_off_and_every_shard_of_many_goes() {
    let link = Link::confirming();
    let shards: Vec<String> = (0..20).map(|i| format!("u{i}/0")).collect();
    let named: Vec<(&str, Option<&str>)> =
        shards.iter().map(|s| (s.as_str(), Some("logs"))).collect();
    let held = FakeHeld::with(&named);
    let looks: Vec<(String, Vec<Look>)> = (0..20)
        .map(|i| {
            let mut seq = vec![Look::Wait(Waiting::Error); 3];
            seq.push(commit(1, 5));
            (format!("u{i}"), seq)
        })
        .collect();
    let looks: Vec<(&str, Vec<Look>)> =
        looks.iter().map(|(u, l)| (u.as_str(), l.clone())).collect();
    let commits = FakeCommits::with(&looks);
    let run = drain(
        &held,
        FakeQuiet::quiet(),
        &commits,
        &Arc::default(),
        &link,
        (2, 2),
        true,
    );
    run.drain.run();
    assert_eq!(run.drain.status().released, 20);
    assert_eq!(
        *run.slept.lock().unwrap(),
        [
            crate::ebs_drain::WAIT_FIRST,
            crate::ebs_drain::WAIT_FIRST * 2,
            crate::ebs_drain::WAIT_FIRST * 4
        ]
    );
    assert_eq!(crate::ebs_drain::split_shard("u/1/7"), Some(("u/1", 7)));
    assert_eq!(crate::ebs_drain::split_shard("/7"), None);
    assert_eq!(crate::ebs_drain::split_shard("u/x"), None);
}

// docs/specs/ebs-drain AC-5
#[test]
fn ac5_a_confirmation_after_the_barrier_keeps_the_shard_until_quiet_again() {
    let link = Link::confirming();
    let held = FakeHeld::with(&[("u1/0", Some("logs"))]);
    let commits = FakeCommits::with(&[("u1", vec![commit(1, 5)])]);
    let quiet = FakeQuiet::after(&[Some(BARRIER), Some(Duration::from_secs(1)), Some(BARRIER)]);
    let run = drain(&held, quiet, &commits, &Arc::default(), &link, (2, 2), true);
    assert!(run.drain.barrier());
    assert_eq!(
        run.drain.evacuate("u1/0", Some("logs")),
        Err(Waiting::Confirming)
    );
    assert!(held.released().is_empty());
    assert_eq!(run.drain.evacuate("u1/0", Some("logs")), Ok(()));
}

// docs/specs/ebs-drain AC-9
#[test]
fn ac9_a_stop_wakes_a_drain_sleeping_on_the_thread() {
    let config = GateConfig {
        mode: Mode::Enforce,
        rule: CopyRule::new(2, 2).expect("rule"),
        deadline: Duration::from_secs(10),
        rate: 0,
        spare: 0,
    };
    let link = Link::confirming();
    let gates = CopyGates::with_clock(
        "d",
        "",
        Arc::new(Fixed(fleet())) as Arc<dyn Leases>,
        Arc::clone(&link) as Arc<dyn ConfirmLink>,
        config,
        Box::new(|| NOW),
    );
    let drain = Evacuation::new(
        Seams {
            // A shard that never goes: the drain backs off between walks.
            held: FakeHeld::with(&[("u1/0", None)]) as Arc<dyn Held>,
            quiet: FakeQuiet::quiet(),
            commits: FakeCommits::with(&[]) as Arc<dyn Commits>,
            record: Arc::new(FakeRecord::default()) as Arc<dyn Record>,
            gates,
        },
        DrainConfig {
            shards: 8,
            budget: Duration::from_secs(10),
            regional: true,
        },
    );
    let running = Arc::clone(&drain);
    let handle = std::thread::spawn(move || running.run());
    while drain.status().held != 1 {
        std::thread::yield_now();
    }
    let stopped = Instant::now();
    drain.stop();
    handle.join().unwrap();
    assert_eq!(drain.status().phase, Phase::Stopped);
    assert!(
        stopped.elapsed() < Duration::from_millis(500),
        "woken, not slept out: {:?}",
        stopped.elapsed()
    );
}

/// Shards in flight by uuid, and the most at once.
type Flying = (Mutex<(BTreeMap<String, usize>, usize)>, std::sync::Condvar);

/// The most distinct shards whose asks were in flight at once, over a drain
/// of four held shards. Its first walk finds them all waiting (no ask) and
/// its source says `first`; the next walk asks, its source saying `then`.
fn most_at_once(first: usize, then: usize) -> usize {
    let flying: Arc<Flying> = Arc::default();
    let target = Arc::new(AtomicUsize::new(first));
    let (seen, wanted) = (Arc::clone(&flying), Arc::clone(&target));
    let link = Link::new(Box::new(move |lease, request| {
        let (lock, woken) = &*seen;
        let mut state = lock.lock().expect("flying");
        *state.0.entry(request.index_uuid.clone()).or_default() += 1;
        state.1 = state.1.max(state.0.len());
        woken.notify_all();
        // Each ask waits until as many shards as the walk's source said are
        // in flight, 2 s at most: a walk asking fewer cannot reach more.
        let deadline = Instant::now() + Duration::from_secs(2);
        while state.0.len() < wanted.load(Ordering::SeqCst) && Instant::now() < deadline {
            state = woken
                .wait_timeout(state, Duration::from_millis(20))
                .expect("flying")
                .0;
        }
        let n = state.0.get_mut(&request.index_uuid).expect("flying");
        *n -= 1;
        if *n == 0 {
            state.0.remove(&request.index_uuid);
        }
        CopyConfirmResponse::Confirmed {
            ephemeral_id: lease.ephemeral_id.clone(),
        }
    }));
    let shards = ["u1", "u2", "u3", "u4"];
    let held: Vec<_> = shards
        .iter()
        .map(|u| (format!("{u}/0"), Some("logs")))
        .collect();
    let held: Vec<_> = held.iter().map(|(s, i)| (s.as_str(), *i)).collect();
    let held = FakeHeld::with(&held);
    let looks: Vec<_> = shards
        .iter()
        .map(|u| (*u, vec![Look::Wait(Waiting::Bucket), commit(1, 5)]))
        .collect();
    let commits = FakeCommits::with(&looks);
    let run = drain(
        &held,
        FakeQuiet::quiet(),
        &commits,
        &Arc::default(),
        &link,
        (2, 2),
        true,
    );
    let read = Arc::new(AtomicUsize::new(0));
    let reads = Arc::clone(&read);
    assert!(run.drain.set_shards_source(Box::new(move || {
        let n = if reads.fetch_add(1, Ordering::SeqCst) == 0 {
            first
        } else {
            then
        };
        target.store(n, Ordering::SeqCst);
        n
    })));
    assert!(!run.drain.set_shards_source(Box::new(|| 1)), "set once");
    run.drain.run();
    assert_eq!(run.drain.status().phase, Phase::Drained);
    assert_eq!(held.released().len(), 4);
    assert!(read.load(Ordering::SeqCst) >= 2, "read at each walk");
    flying.0.lock().expect("flying").1
}

// docs/specs/ebs-settings AC-7
#[test]
fn ac7_a_walk_asks_about_as_many_shards_at_once_as_its_source_says_now() {
    assert_eq!(most_at_once(4, 1), 1, "one shard at a time");
    assert_eq!(most_at_once(1, 4), 4, "all four at once, read again");
    // 0 asks about one at a time rather than none.
    assert_eq!(most_at_once(4, 0), 1);
}
