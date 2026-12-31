//! Closing an epoch where a lagging replica's next entries are below
//! every holder's trim (docs/specs/ebs-quorum-wedge AC-3, AC-5): it is
//! sent a run starting at that trim, a refused jump fails the close with
//! no register write, and two closers, one jumping and one filling,
//! leave the same bytes everywhere.

use std::sync::Arc;
use std::time::Duration;

use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_quorum_log::{ReadRange, Refusal};
use oss_writer::log::quorum::{Appended, CloseConfig, CloseError, Closed, LogPeer, close_epoch};

use super::rig::*;

fn close(r: &Rig, epoch: u64) -> Result<Closed, CloseError> {
    let ensembles = Ensembles::new(r.state.as_ref(), "t/", "w").unwrap();
    let link = Arc::clone(&r.link) as Arc<dyn LogPeer>;
    close_epoch(
        &ensembles,
        &link,
        "w",
        epoch,
        CloseConfig {
            seal_timeout: Duration::from_millis(500),
        },
    )
}

fn state_of(r: &Rig, epoch: u64) -> EnsembleState {
    Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap()
        .epoch(epoch)
        .unwrap()
        .state
}

fn read_from(r: &Rig, node: &str, epoch: u64, from: u64) -> Result<usize, Refusal> {
    let mut out = Vec::new();
    r.link
        .replica(node)
        .read_live(
            &ReadRange {
                writer: "w",
                epoch,
                from,
                to: from,
                max_bytes: 1 << 20,
                headers: false,
            },
            &mut out,
        )
        .map(|read| read.entries.len())
}

fn wait_holds(r: &Rig, node: &str, epoch: u64, n: u64) {
    let until = std::time::Instant::now()
        .checked_add(Duration::from_secs(10))
        .unwrap();
    while !holds(r, node, epoch, n) {
        assert!(std::time::Instant::now() < until, "{node} never held {n}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Entries 0 to 4 on the writer and `b` (`c` may still lag: an append
/// acks on its first peer); `c` then misses 5, which the
/// writer and `b` hold untrimmed; 6 and 7 reach the writer alone with
/// trim 6. Answers the epoch and the peers `(b, c)`.
fn spread(r: &Rig) -> (u64, String, String) {
    let epoch = r.log.open_epoch().unwrap();
    for n in 0..=4 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
        // No replica is busy at the next append, so every one holds 0 to 4.
        settle(|| r.log.stats());
    }
    let peers = peers_of(r, epoch);
    let (b, c) = (peers[1].clone(), peers[2].clone());
    r.link.set(&c, Mode::Down);
    assert_eq!(r.log.append(epoch, 5, 0, &frame(5)), Appended::Landed);
    wait_holds(r, &b, epoch, 5);
    r.link.set(&b, Mode::Down);
    for n in 6..=7 {
        let appended = r.log.append(epoch, n, 6, &frame(n));
        assert!(matches!(appended, Appended::Unknown { .. }), "{appended:?}");
    }
    // A run to `b` or `c` still waiting for its thread would otherwise land
    // 6 and 7 once the test brings that peer back.
    settle(|| r.log.stats());
    r.link.set("w", Mode::Down);
    (epoch, b, c)
}

#[test]
fn a_refused_jump_fails_the_close_and_writes_nothing() {
    let r = rig(config());
    let (epoch, b, c) = spread(&r);
    r.link.set("w", Mode::Up);
    r.link.set(&c, Mode::Up);
    r.link.failing_recovers.lock().unwrap().insert(c.clone());
    let err = close(&r, epoch).unwrap_err();
    assert!(matches!(err, CloseError::Recovery(_)), "{err:?}");
    assert_eq!(state_of(&r, epoch), EnsembleState::Open);
    // Once the jump lands, the close does, with both answered replicas
    // holding `L` and `c`'s gap trimmed, not lacking.
    r.link.failing_recovers.lock().unwrap().clear();
    let closed = close(&r, epoch).unwrap();
    assert_eq!(
        (closed.last, closed.jumped, closed.recovered),
        (Some(7), 1, 2)
    );
    assert_eq!(state_of(&r, epoch), EnsembleState::Closed(Some(7)));
    assert!(holds(&r, "w", epoch, 7) && holds(&r, &c, epoch, 7));
    assert_eq!(
        read_from(&r, &c, epoch, 5),
        Err(Refusal::Trimmed { trim: 6 })
    );
    drop(b);
}

#[test]
fn a_replica_holding_nothing_of_the_epoch_takes_the_holders_trim() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    let (b, c) = (peers[1].clone(), peers[2].clone());
    // `c` never takes an entry; 0 and 1 land on the writer and `b`, then
    // 2 and 3 on the writer alone with trim 2.
    r.link.set(&c, Mode::Down);
    for n in 0..=1 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    wait_holds(&r, &b, epoch, 1);
    r.link.set(&b, Mode::Down);
    for n in 2..=3 {
        let appended = r.log.append(epoch, n, 2, &frame(n));
        assert!(matches!(appended, Appended::Unknown { .. }), "{appended:?}");
    }
    r.link.set(&c, Mode::Up);
    let closed = close(&r, epoch).unwrap();
    assert_eq!((closed.last, closed.recovered), (Some(3), 2));
    assert!(holds(&r, &c, epoch, 3));
    assert_eq!(
        read_from(&r, &c, epoch, 1),
        Err(Refusal::Trimmed { trim: 2 })
    );
}

#[test]
fn two_closers_one_jumping_and_one_filling_leave_one_l_and_the_same_bytes() {
    for round in 0..12 {
        let r = rig(config());
        let (epoch, b, c) = spread(&r);
        // Each seal answers after a random wait: a closer's quorum may be
        // the writer and `c` (`c` jumps over 5), all three (`c` filled 5
        // from `b`), or `b` and `c` (`L` 5).
        for node in ["w", b.as_str(), c.as_str()] {
            r.link.set(node, Mode::Jittered(Duration::from_millis(3)));
        }
        let outcomes: Vec<Result<Closed, CloseError>> = std::thread::scope(|s| {
            let x = s.spawn(|| close(&r, epoch));
            let y = s.spawn(|| close(&r, epoch));
            vec![x.join().unwrap(), y.join().unwrap()]
        });
        let EnsembleState::Closed(Some(l)) = state_of(&r, epoch) else {
            // Both refused (each one's run trimmed by the other): a third
            // close settles it.
            assert!(outcomes.iter().all(Result::is_err), "{outcomes:?}");
            close(&r, epoch).unwrap();
            continue;
        };
        assert!(l == 5 || l == 7, "round {round}: L {l}");
        for o in outcomes.iter().flatten() {
            assert_eq!(
                o.last,
                Some(l),
                "round {round}: every landed close answers the one L"
            );
        }
        // Whatever each replica holds of [0, 7], it holds the writer's bytes.
        for node in ["w", b.as_str(), c.as_str()] {
            for n in 0..=7 {
                let mut out = Vec::new();
                let read = r.link.replica(node).read_live(
                    &ReadRange {
                        writer: "w",
                        epoch,
                        from: n,
                        to: n,
                        max_bytes: 1 << 20,
                        headers: false,
                    },
                    &mut out,
                );
                if let Ok(read) = read
                    && let Some((_, range)) = read.entries.first()
                {
                    assert_eq!(
                        out[range.clone()],
                        frame(n),
                        "round {round}: {node} entry {n}"
                    );
                }
            }
        }
    }
}

/// Runs `then` once, just before the first recovered run to `node`.
fn before_recover_to(r: &Rig, node: &str, then: impl Fn() + Send + Sync + 'static) {
    let node = node.to_owned();
    let once = std::sync::atomic::AtomicBool::new(false);
    *r.link.on_recover.lock().unwrap() = Some(Arc::new(move |to| {
        if to == node && !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            then();
        }
    }));
}

#[test]
fn a_closer_filling_entry_by_entry_after_another_jumped_is_refused_and_writes_nothing() {
    let r = Arc::new(rig(config()));
    let (epoch, b, c) = spread(&r);
    // The writer's copy answers Y's seal far later than `b` and `c` do,
    // even on a loaded runner, so Y's seal quorum is `b` and `c`: `L` 5,
    // `c` filled from its next entry with what `b` holds. Just before Y's
    // run reaches `c`, X seals the writer (answering at once again) and
    // `c` (`b` down), jumps `c` to the trim, 6, and closes at 7.
    r.link.set("w", Mode::Slow(Duration::from_secs(2)));
    r.link.set(&b, Mode::Up);
    r.link.set(&c, Mode::Up);
    let x = Arc::clone(&r);
    let (xb, xc) = (b.clone(), c.clone());
    before_recover_to(&r, &c, move || {
        x.link.set("w", Mode::Up);
        x.link.set(&xb, Mode::Down);
        let closed = close(&x, epoch).unwrap();
        assert_eq!((closed.last, closed.jumped), (Some(7), 1));
        assert!(holds(&x, &xc, epoch, 7));
        x.link.set(&xb, Mode::Up);
    });
    let err = close(&r, epoch).unwrap_err();
    assert!(
        matches!(&err, CloseError::Recovery(why) if why.contains("Trimmed")),
        "{err:?}"
    );
    *r.link.on_recover.lock().unwrap() = None;
    assert_eq!(state_of(&r, epoch), EnsembleState::Closed(Some(7)));
    // A retry answers the register's `L`.
    r.link.set("w", Mode::Up);
    assert_eq!(close(&r, epoch).unwrap().last, Some(7));
    for n in 6..=7 {
        assert_eq!(held_from(&r, &c, epoch, n, n), vec![(n, frame(n))]);
    }
}
