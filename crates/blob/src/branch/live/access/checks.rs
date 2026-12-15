//! Admission batching tests.
use super::*;
#[test]
fn simultaneous_checks_share_only_the_next_read() {
    use crate::{Emulator, S3Op, emulator::hold::Release};
    let e = Arc::new(Emulator::new(1 << 20, 17));
    let a = Access::new(e.clone(), "test", "test".into());
    let permit = a.output().unwrap();
    let n = e.meter().total();
    let hold = e.hold_next(S3Op::Get, 1);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| a.accepting());
        assert!(hold[0].wait_arrived(Duration::from_secs(5)));
        for _ in 0..16 {
            scope.spawn(|| assert_eq!(a.accepting(), Ok(true)));
        }
        let start = Instant::now();
        while Arc::strong_count(&a.checks.next.lock().unwrap()) != 17 {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
        hold[0].release(Release::Land);
        assert_eq!(first.join().unwrap(), Ok(true));
    });
    assert_eq!(e.meter().total() - n, 2);
    e.fail_next(S3Op::Get, 1);
    assert!(a.accepting().is_err());
    drop(permit);
}

#[test]
fn paged_join_rechecks_after_a_drain_overtakes_its_put() {
    use crate::{Emulator, S3Op, emulator::hold::Release};
    let e = Arc::new(Emulator::new(1 << 20, 17));
    let a = Access::new(e.clone(), "test", "test".into());
    a.set("dev", "logs", "sam", Some(false), Duration::ZERO)
        .unwrap();
    let grant = grant("dev", "logs", "sam", false).unwrap();
    a.update(|page| {
        page.data.push_str("@00000000000000000000000000000001:1\n");
        Ok(())
    })
    .unwrap();
    let held = e.hold_next(S3Op::Put, 1);
    std::thread::scope(|scope| {
        let joining = scope.spawn(|| {
            let mut ticket = a.reserve().unwrap();
            a.paged_join(&mut ticket, "+test", |p| {
                p.contains(&grant).then_some(()).ok_or(BlobError::NotFound)
            })
        });
        assert!(held[0].wait_arrived(Duration::from_secs(5)));
        let result = a.set("dev", "logs", "sam", None, Duration::ZERO);
        held[0].release(Release::Land);
        result.unwrap();
        assert!(matches!(joining.join().unwrap(), Err(BlobError::NotFound)));
    });
    assert!(a.accepting().unwrap());
    assert_eq!(a.status().unwrap().registrations, 0);
}

#[test]
fn peer_completes_a_grant_while_its_original_writer_is_paused() {
    use crate::{Emulator, S3Op, emulator::hold::Release};
    let e = Arc::new(Emulator::new(1 << 20, 17));
    let writer = Access::new(e.clone(), "test", "test".into());
    let peer = Access::new(e.clone(), "test", "test".into());
    writer
        .update(|p| {
            p.data.push_str("spill\n");
            Ok(())
        })
        .unwrap();
    let hold = e.hold_next(S3Op::Put, 2);
    std::thread::scope(|scope| {
        let original = scope.spawn(|| writer.set("dev", "logs", "sam", Some(true), Duration::ZERO));
        assert!(hold[0].wait_arrived(Duration::from_secs(5)));
        hold[0].release(Release::Land);
        assert!(hold[1].wait_arrived(Duration::from_secs(5)));
        let admitted = peer.enter("dev", "logs", "sam", true);
        let allowed = admitted.is_ok();
        drop(admitted);
        let revoked = peer.set("dev", "logs", "sam", None, Duration::ZERO);
        hold[1].release(Release::Land);
        assert_eq!(original.join().unwrap(), Err(BlobError::Conflict));
        assert!(allowed);
        revoked.unwrap();
        assert!(peer.enter("dev", "logs", "sam", false).is_err());
        assert!(peer.accepting().unwrap());
    });
}

#[test]
fn lost_revoke_ack_is_recoverable_without_forgiving_an_emitter() {
    use crate::{Emulator, S3Op};
    let e = Arc::new(Emulator::new(1 << 20, 17));
    let writer = Access::new(e.clone(), "test", "test".into());
    let peer = Access::new(e.clone(), "test", "test".into());
    writer
        .update(|p| {
            p.data.push_str("spill\n");
            Ok(())
        })
        .unwrap();
    let n = e.meter().total();
    writer
        .set("dev", "logs", "sam", Some(false), Duration::ZERO)
        .unwrap();
    assert_eq!(e.meter().total() - n, 6);
    let active = writer.enter("dev", "logs", "sam", false).unwrap();
    e.lose_response_next(S3Op::Put, 1);
    assert!(
        writer
            .set("dev", "logs", "sam", None, Duration::ZERO)
            .is_err()
    );
    assert_eq!(peer.status().unwrap().phase, "grant");
    assert!(!writer.accepting().unwrap());
    e.lose_response_next(S3Op::Put, 1);
    assert!(peer.fence(Duration::ZERO).is_err());
    assert_eq!(peer.status().unwrap().phase, "grant");
    assert!(peer.fence(Duration::ZERO).is_err());
    let status = peer.status().unwrap();
    assert_eq!((status.phase, status.registrations), ("draining", 1));
    assert!(!writer.accepting().unwrap());
    drop(active);
    assert!(peer.accepting().unwrap());
    assert!(peer.enter("dev", "logs", "sam", false).is_err());
    let exclusive = writer.fence(Duration::ZERO).unwrap();
    assert!(peer.output().is_err());
    assert_eq!(peer.status().unwrap().phase, "exclusive");
    drop(exclusive);
}

#[test]
fn offline_recovery_preserves_permissions_and_discards_only_the_fenced_directory() {
    let e = Arc::new(crate::Emulator::new(2 << 20, 19));
    let a = Access::new(e.clone(), "test", "test".into());
    a.set("dev", "logs", "sam", Some(false), Duration::ZERO)
        .unwrap();
    let mut active = a.reserve().unwrap();
    a.paged_join(&mut active, "+held", |_| Ok(())).unwrap();
    assert!(a.registered(&a.load().unwrap(), &active.id).unwrap());
    let mut duplicate = a.reserve().unwrap();
    assert_eq!(
        a.paged_join(&mut duplicate, "+held", |_| Ok(())),
        Err(BlobError::Conflict)
    );
    assert_eq!(
        a.set("dev", "logs", "other", None, Duration::ZERO),
        Err(BlobError::Conflict)
    );
    let closed = a.status().unwrap();
    assert_eq!(closed.phase, "draining");
    assert_eq!(
        a.paged_join(&mut duplicate, "+new", |_| Ok(())),
        Err(BlobError::Unavailable)
    );
    assert!(
        a.set("dev", "logs", "sam", Some(true), Duration::ZERO)
            .is_err()
    );
    a.finish_offline_drain(closed.generation).unwrap();
    assert!(!a.registered(&a.load().unwrap(), &active.id).unwrap());
    assert_eq!(a.status().unwrap().registrations, 0);
    drop(active);
    drop(a.enter("dev", "logs", "sam", false).unwrap());
    assert!(a.enter("dev", "logs", "sam", true).is_err());
    assert!(a.enter("dev", "logs", "other", false).is_err());
}

#[test]
fn offline_recovery_loses_to_a_newer_barrier_generation() {
    use crate::{S3Op, emulator::hold::Release};
    let e = Arc::new(crate::Emulator::new(2 << 20, 19));
    let a = Access::new(e.clone(), "test", "test".into());
    let active = a.output().unwrap();
    assert!(a.set("dev", "logs", "sam", None, Duration::ZERO).is_err());
    let closed = a.status().unwrap();
    let hold = e.hold_next(S3Op::Put, 1);
    std::thread::scope(|scope| {
        let old = scope.spawn(|| a.finish_offline_drain(closed.generation));
        assert!(hold[0].wait_arrived(Duration::from_secs(5)));
        drop(active);
        let owner = a.fence(Duration::ZERO).unwrap();
        hold[0].release(Release::Land);
        assert_eq!(old.join().unwrap(), Err(BlobError::Conflict));
        assert!(!a.accepting().unwrap());
        drop(owner);
    });
}

#[test]
fn invalid_permissions_and_partial_grants_fail_closed() {
    let e = Arc::new(crate::Emulator::new(2 << 20, 13));
    let a = Access::new(e.clone(), "test", "test".into());
    let read = grant("dev", "logs", "sam", false).unwrap();
    let key = Access::spill_key(&a.key, &read);
    let (_, digest) = key.rsplit_once('-').unwrap();
    for suffix in ["0:3", "0:2:0", "x:2"] {
        // ALLOC: one test digest and invalid suffix.
        assert!(policy::grant_record(&format!("~{digest}:{suffix}")).is_err());
    }
    assert!(policy::grant_record("~bad:0:1").is_err());
    // ALLOC: a pending grant missing its required spill marker.
    let pending = format!("~{digest}:0:2\n");
    let SwapOutcome::Applied(g) = e.create_register(&a.key, pending.as_bytes()).unwrap() else {
        panic!()
    };
    assert!(a.output().is_err());
    assert!(e.head(&key).unwrap().is_none());
    assert!(matches!(
        e.swap_register(&a.key, g, b"open\nspill\n").unwrap(),
        SwapOutcome::Applied(_)
    ));
    e.create_register(&key, &[3]).unwrap();
    assert!(a.enter("dev", "logs", "sam", false).is_err());
    assert!(
        a.set("dev", "logs", "sam", Some(true), Duration::ZERO)
            .is_err()
    );
    assert_eq!(a.status().unwrap().registrations, 0);
}

#[test]
fn broken_directories_and_oversize_updates_never_hide_a_registration() {
    let e = Arc::new(crate::Emulator::new(2 << 20, 27));
    let a = Access::new(e.clone(), "test", "test".into());
    let active = a.output().unwrap();
    let observed = a.status().unwrap();
    let result = a.update(|p| {
        // ALLOC: a test edit one byte above the page limit.
        p.data.extend(std::iter::repeat_n(
            'x',
            LIMIT.saturating_add(1).saturating_sub(p.data.len()),
        ));
        Ok(())
    });
    assert_eq!(result, Err(BlobError::Unavailable));
    assert_eq!(a.status().unwrap().generation, observed.generation);
    let mut stale = a.load().unwrap();
    stale.data.push_str("@bad:2\n");
    assert!(stale.directory().is_err());
    a.update(|_| Ok(())).unwrap();
    let n = e.meter().total();
    assert_eq!(
        a.modify(
            &a.key,
            || {
                // ALLOC: each attempt gets the same stale test page.
                Ok(Page {
                    data: stale.data.clone(),
                    generation: stale.generation,
                    _reserved: None,
                })
            },
            |_| Ok(())
        ),
        Err(BlobError::Conflict)
    );
    assert_eq!(e.meter().total() - n, 12);
    assert_eq!(a.status().unwrap().registrations, 1);
    drop(active);
}

#[test]
fn replay_rejects_an_unrelated_target_or_a_generation_ahead_of_storage() {
    let e = Arc::new(crate::Emulator::new(8 << 20, 15));
    LiveStore::initialize(&*e, "main/").unwrap();
    let a = LiveStore::open(e.clone(), "main/").unwrap().access();
    let owner = "!00000000000000000000000000000001.00000000000000000000000000000002";
    let mut g = 0;
    for (key, expected) in [
        ("main/indices/logs", 0u64),
        ("main/security/roles/_version", 9),
    ] {
        // ALLOC: a small conditional redo record.
        let mut redo = format!("{owner}\n{key}\n").into_bytes();
        redo.extend_from_slice(&expected.to_le_bytes());
        redo.extend_from_slice(b"bad");
        let SwapOutcome::Applied(next) = e.swap_register(&a.redo_key(), g, &redo).unwrap() else {
            panic!()
        };
        g = next;
        assert!(a.settle(owner).is_err());
        assert!(e.head(key).unwrap().is_none());
    }
}

#[test]
fn legacy_supervision_requires_an_exact_exit_and_retries_transient_storage_failures() {
    let e = Arc::new(crate::Emulator::new(8 << 20, 15));
    LiveStore::initialize(&*e, "main/").unwrap();
    let a = LiveStore::open(e.clone(), "main/").unwrap().access();
    let child = token().unwrap();
    // ALLOC: one legacy supervised owner with fixed size nonce.
    let header = format!("!{}.{child}\n", token().unwrap());
    e.create_register(&a.key, header.as_bytes()).unwrap();
    assert!(a.recover_policy(a.status().unwrap().generation).is_err());
    a.retire_matching(|_| false).unwrap();
    assert!(!a.accepting().unwrap());
    e.fail_next(crate::S3Op::Get, 1);
    a.retry_recovery(|| a.retire_matching(|id| id == child))
        .unwrap();
    assert!(a.accepting().unwrap());
}

#[test]
fn a_relay_cannot_reuse_an_old_verdict_or_clear_a_registration() {
    let e = Arc::new(crate::Emulator::new(2 << 20, 31));
    let gateway = Access::new(e.clone(), "test", "test".into());
    let source = Access::new(e.clone(), "test", "test".into());
    let held = gateway.output().unwrap();
    let mut saved = None;
    assert!(
        gateway
            .poll_via(|msg| {
                saved = Some(source.answer_poll(msg).unwrap());
                saved.clone()
            })
            .unwrap()
    );
    assert!(
        source
            .set("dev", "logs", "sam", None, Duration::ZERO)
            .is_err()
    );
    assert!(!gateway.poll_via(|_| saved).unwrap());
    assert!(
        !gateway
            .poll_via(|msg| source.answer_poll(msg).ok())
            .unwrap()
    );
    assert!(!gateway.poll_via(|_| None).unwrap());
    assert!(source.answer_poll(b"other").is_err());
    assert!(
        source
            .answer_poll(b"test00000000000000000000000000000000+")
            .is_err()
    );
    assert!(
        !gateway
            .poll_via(|challenge| {
                // ALLOC: one simulated inline registration challenge.
                let mut forged = challenge.to_vec();
                forged.extend([1, 1]);
                Some(forged)
            })
            .unwrap()
    );
    assert!(
        !gateway
            .poll_via(|challenge| {
                // ALLOC: one simulated inline registration challenge.
                let mut expired = challenge.to_vec();
                expired.push(1);
                std::thread::sleep(Duration::from_millis(55));
                Some(expired)
            })
            .unwrap()
    );
    e.fail_next(crate::S3Op::Get, 1);
    assert!(gateway.poll_via(|_| None).is_err());
    assert_eq!(source.status().unwrap().registrations, 1);
    drop(held);
    assert!(source.accepting().unwrap());
}

#[test]
fn independent_gateways_share_a_new_read_on_the_relay() {
    use crate::{S3Op, emulator::hold::Release};
    let e = Arc::new(crate::Emulator::new(4 << 20, 57));
    let new = || Access::new(e.clone(), "test", "test".into());
    let source = new();
    // ALLOC: bounded simulated fleet for the overlap test.
    let gateways: Vec<_> = (0..12).map(|_| new()).collect();
    let tickets: Vec<_> = gateways.iter().map(|a| a.output().unwrap()).collect();
    let before = e.meter().total();
    let hold = e.hold_next(S3Op::Get, 1);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| source.accepting());
        assert!(hold[0].wait_arrived(Duration::from_secs(5)));
        for ticket in &tickets {
            let relay = &source;
            scope.spawn(move || {
                // ALLOC: one simulated inline registration challenge.
                let challenge = format!("test{}{}", token().unwrap(), ticket.id);
                assert_eq!(
                    relay.answer_poll(challenge.as_bytes()).unwrap().last(),
                    Some(&1)
                );
            });
        }
        let start = Instant::now();
        while Arc::strong_count(&source.checks.next.lock().unwrap()) != 13 {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
        hold[0].release(Release::Land);
        assert_eq!(first.join().unwrap(), Ok(true));
    });
    assert_eq!(e.meter().total() - before, 2);
    drop(tickets);
}

#[test]
fn overlapping_joins_and_output_checks_observe_a_racing_revoke() {
    use crate::{S3Op, emulator::hold::Release};
    let e = Arc::new(crate::Emulator::new(4 << 20, 57));
    let gateway = Access::new(e.clone(), "test", "test".into());
    let source = Access::new(e.clone(), "test", "test".into());
    source
        .set("dev", "logs", "sam", Some(false), Duration::ZERO)
        .unwrap();
    let ticket = gateway.output().unwrap();
    let hold = e.hold_next(S3Op::Get, 1);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| gateway.accepting());
        assert!(hold[0].wait_arrived(Duration::from_secs(5)));
        let join = scope.spawn(|| gateway.enter("dev", "logs", "sam", false));
        let output = scope.spawn(|| gateway.accepting());
        let start = Instant::now();
        while Arc::strong_count(&gateway.checks.next.lock().unwrap()) != 3 {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
        assert!(
            source
                .set("dev", "logs", "sam", None, Duration::ZERO)
                .is_err()
        );
        hold[0].release(Release::Land);
        let _ = first.join().unwrap().unwrap();
        assert!(join.join().unwrap().is_err());
        assert_eq!(output.join().unwrap(), Ok(false));
    });
    drop(ticket);
}
