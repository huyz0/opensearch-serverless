//! Peer decisions order publications independently of system timestamps.
use super::*;
use oss_blob::branch::live::CutStep;
use std::sync::atomic::{AtomicBool, Ordering};

fn setup() -> (Arc<Emulator>, LiveStore, LiveStore) {
    let e = Arc::new(emulator());
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    (
        e.clone(),
        LiveStore::open(e.clone(), "main/").unwrap(),
        LiveStore::open(e, "main/").unwrap(),
    )
}

#[test]
fn global_branch_keeps_causal_predecessors_during_churn() {
    let (e, c, p) = setup();
    let bit = Arc::new(AtomicBool::new(false));
    let key = "main/indices/logs";
    let mut g = create(&p, key, b"initial");
    c.fork_global(
        "cut",
        Some("logs"),
        |d| {
            assert_eq!(d, b"before");
            Ok(())
        },
        |phase, id, reply| {
            match phase {
                CutStep::Arm => {
                    let b = bit.clone();
                    reply(&p.arm_cut(id, Arc::new(move || Some(b.load(Ordering::Acquire))))?);
                }
                CutStep::Flip => bit.store(true, Ordering::Release),
                CutStep::Report => reply(&p.cut_report(id)?),
                CutStep::Finish => {
                    p.finish_cut(id);
                    return Ok(());
                }
            }
            let start = e.meter().total();
            for _ in 0..12 {
                let SwapOutcome::Applied(next) = p.swap_register(
                    key,
                    g,
                    if bit.load(Ordering::Acquire) {
                        b"after"
                    } else {
                        b"before"
                    },
                )?
                else {
                    panic!()
                };
                g = next;
            }
            assert_eq!(e.meter().total() - start, 12);
            Ok(())
        },
    )
    .unwrap();
    p.collect().unwrap();
    let live = LiveStore::open(e, "main/").unwrap();
    assert_eq!(read(&live.mount("cut").unwrap(), "indices/logs"), b"before");
    assert_eq!(read(&live, key), b"after");
}

#[test]
fn missing_attempt_or_unseen_host_cannot_hide_a_dependency() {
    let (e, c, p) = setup();
    let other = LiveStore::open(e.clone(), "main/").unwrap();
    for n in 0..2 {
        let mut reports = 0;
        let outcome = c.fork_global(
            "unsafe",
            None,
            |_| panic!(),
            |step, id, reply| {
                match step {
                    CutStep::Arm => {
                        let initial = p.arm_cut(id, Arc::new(|| None))?;
                        reply(&initial);
                        let key = format!("main/indices/missing{n}");
                        create(if n == 0 { &p } else { &other }, &key, b"dependency");
                    }
                    CutStep::Flip => {}
                    CutStep::Report => {
                        reports += 1;
                        reply(&p.cut_report(id)?);
                        reply(&[0; 16]);
                        let mut bad = p.cut_report(id)?[..32].to_vec();
                        bad.push(1);
                        reply(&bad);
                        bad.extend([255; 17]);
                        reply(&bad);
                    }
                    CutStep::Finish => p.finish_cut(id),
                }
                Ok(())
            },
        );
        assert_eq!(outcome, Err(BlobError::Conflict));
        assert_eq!(reports, 2);
        assert!(c.mount("unsafe").is_err());
    }
}

#[test]
fn seed_loss_releases_observers_and_gc_reservation() {
    let (e, c, p) = setup();
    let mut finished = false;
    let r = c.fork_global(
        "retry",
        None,
        |_| panic!(),
        |step, id, _| {
            match step {
                CutStep::Arm => {
                    p.arm_cut(id, Arc::new(|| panic!()))?;
                }
                CutStep::Flip => return Err(BlobError::Unavailable),
                CutStep::Finish => {
                    p.finish_cut(id);
                    finished = true;
                }
                CutStep::Report => panic!(),
            }
            Ok(())
        },
    );
    assert_eq!(r, Err(BlobError::Unavailable));
    assert!(finished);
    let start = e.meter().total();
    create(&p, "main/indices/logs", b"before");
    assert_eq!(e.meter().total() - start, 1);
    c.fork_global("retry", None, |_| panic!(), |_, _, _| Ok(()))
        .unwrap();
    assert_eq!(read(&c.mount("retry").unwrap(), "indices/logs"), b"before");
}

#[test]
fn late_preparation_and_old_finish_cannot_relabel_a_new_round() {
    let (_, legacy) = catalog();
    assert!(legacy.arm_cut([0; 16], Arc::new(|| None)).is_err());
    assert!(
        legacy
            .fork_global("x", None, |_| panic!(), |_, _, _| Ok(()))
            .is_err()
    );
    let (e, c, p) = setup();
    p.arm_cut([0; 16], Arc::new(|| Some(true))).unwrap();
    assert!(p.arm_cut([0; 16], Arc::new(|| None)).is_err());
    let held = e.hold_next(S3Op::Put, 1);
    std::thread::scope(|s| {
        let upload = s.spawn(|| create(&p, "main/indices/late", b"late"));
        assert!(held[0].wait_arrived(std::time::Duration::from_secs(5)));
        c.fork_global(
            "new",
            None,
            |_| panic!(),
            |step, id, reply| {
                match step {
                    CutStep::Arm => {
                        reply(&p.arm_cut(id, Arc::new(|| Some(true)))?);
                        p.finish_cut([0; 16]);
                        assert!(p.cut_report([0; 16]).is_err());
                    }
                    CutStep::Flip => {
                        held[0].release(oss_blob::emulator::hold::Release::Land);
                        while !upload.is_finished() {
                            std::thread::yield_now()
                        }
                        create(&p, "main/indices/after", b"later");
                    }
                    CutStep::Report => reply(&p.cut_report(id)?),
                    CutStep::Finish => p.finish_cut(id),
                }
                Ok(())
            },
        )
        .unwrap();
    });
    let view = c.mount("new").unwrap();
    assert_eq!(read(&view, "indices/late"), b"late");
    assert!(view.head("indices/after").unwrap().is_none());
}

pub(super) fn scale(e: &Arc<Emulator>, p: &LiveStore) {
    let c = LiveStore::open(e.clone(), "main/").unwrap();
    let bit = Arc::new(AtomicBool::new(false));
    let mut reports = 0usize;
    let mut writes = 0u64;
    let start = e.meter().total();
    c.fork_global(
        "clockless",
        None,
        |_| panic!(),
        |step, id, reply| {
            match step {
                CutStep::Arm => {
                    let b = bit.clone();
                    reply(&p.arm_cut(id, Arc::new(move || Some(b.load(Ordering::Acquire))))?);
                }
                CutStep::Flip => bit.store(true, Ordering::Release),
                CutStep::Report => {
                    let response = p.cut_report(id)?;
                    for entries in response[32..].chunks(36) {
                        let mut body = response[..32].to_vec();
                        body.extend_from_slice(entries);
                        reply(&body);
                        reports = reports.checked_add(1).unwrap();
                    }
                    return Ok(());
                }
                CutStep::Finish => {
                    p.finish_cut(id);
                    return Ok(());
                }
            }
            let kind = if step == CutStep::Arm {
                "early"
            } else {
                "late"
            };
            let prior = e.meter().total();
            for i in 0..4096 {
                create(p, &format!("main/segments/{kind}#u#{i}/manifest"), b"test");
            }
            writes = writes
                .checked_add(e.meter().total().checked_sub(prior).unwrap())
                .unwrap();
            Ok(())
        },
    )
    .unwrap();
    let fork = e
        .meter()
        .total()
        .checked_sub(start)
        .unwrap()
        .checked_sub(writes)
        .unwrap();
    println!("global fork={fork} writes={writes} reports={reports}");
    assert_eq!((fork, writes, reports), (3, 8192, 2048));
    let view = c.mount("clockless").unwrap();
    assert_eq!(read(&view, "indices/logs-5000000"), b"descriptor");
    assert_eq!(read(&view, "segments/early#u#14/manifest"), b"test");
    assert!(view.head("segments/late#u#14/manifest").unwrap().is_none());
}
#[test]
fn unreachable_seed_is_not_retried_on_every_write() {
    let (e, _, p) = setup();
    let attempted = Arc::new(AtomicBool::new(false));
    let seen = attempted.clone();
    p.arm_cut(
        [1; 16],
        Arc::new(move || {
            assert!(!seen.swap(true, Ordering::AcqRel));
            None
        }),
    )
    .unwrap();
    let start = e.meter().total();
    for n in 0..32 {
        create(&p, &format!("main/indices/i{n}"), b"value");
    }
    assert!(attempted.load(Ordering::Acquire));
    assert_eq!(e.meter().total() - start, 32);
    assert_eq!(p.cut_report([1; 16]).unwrap().len(), 32);
}

#[test]
fn delayed_post_decision_receipt_resolves_in_second_report() {
    let (_, c, p) = setup();
    let mut reports = 0;
    c.fork_global(
        "resolved",
        None,
        |_| panic!(),
        |phase, id, reply| {
            match phase {
                CutStep::Arm => reply(&p.arm_cut(id, Arc::new(|| Some(true)))?),
                CutStep::Flip => {
                    create(&p, "main/indices/logs", b"after");
                }
                CutStep::Report => {
                    reports += 1;
                    if reports == 2 {
                        reply(&p.cut_report(id)?)
                    }
                }
                CutStep::Finish => p.finish_cut(id),
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(reports, 2);
    assert!(
        c.mount("resolved")
            .unwrap()
            .head("indices/logs")
            .unwrap()
            .is_none()
    );
}
#[test]
fn inverted_durable_timestamps_cannot_reverse_a_cross_host_dependency() {
    use oss_blob::branch::live::Partitions;
    use sha2::{Digest, Sha256};
    let (e, c, p) = setup();
    let second = LiveStore::open(e.clone(), "main/").unwrap();
    let bit = Arc::new(AtomicBool::new(false));
    let peers = [p, second];
    let keys = ["main/indices/logs", "main/indices/orders"];
    let lanes = ["logs", "orders"].map(|k| Partitions::Wide.partition(k, 0));
    assert_ne!(lanes[0], lanes[1]);
    c.fork_global(
        "skew",
        None,
        |_| panic!(),
        |step, id, answer| {
            match step {
                CutStep::Arm => {
                    for peer in &peers {
                        let b = bit.clone();
                        answer(
                            &peer.arm_cut(id, Arc::new(move || Some(b.load(Ordering::Acquire))))?,
                        );
                    }
                }
                CutStep::Flip => {
                    bit.store(true, Ordering::Release);
                    assert_eq!(read(&peers[1], keys[0]), b"committed");
                }
                CutStep::Report => {
                    for peer in &peers {
                        answer(&peer.cut_report(id)?)
                    }
                    return Ok(());
                }
                CutStep::Finish => {
                    for peer in &peers {
                        peer.finish_cut(id)
                    }
                    return Ok(());
                }
            }
            let i = usize::from(step == CutStep::Flip);
            create(&peers[i], keys[i], b"committed");
            // Inject opposing clock offsets into two independent first slots.
            // Preserve the header checksum so both records decode on restart.
            let lane = lanes[i];
            let slot = format!(
                "main/live-journal-v2/w{:02}/18446744073709551614-{:03}",
                lane / 128,
                lane % 128
            );
            let mut raw = get_all(&*e, &slot, ByteRange::Full)?;
            let stamp = [u64::MAX, 1][i].to_be_bytes();
            let digest = Sha256::new()
                .chain_update(1u64.to_be_bytes())
                .chain_update(&raw[8..24])
                .chain_update(stamp)
                .finalize();
            raw[52..60].copy_from_slice(&stamp);
            raw[60..68].copy_from_slice(&digest[..8]);
            put(&*e, &slot, &raw);
            Ok(())
        },
    )
    .unwrap();
    let live = LiveStore::open(e, "main/").unwrap();
    let child = live.mount("skew").unwrap();
    assert_eq!(read(&child, "indices/logs"), b"committed");
    assert!(child.head("indices/orders").unwrap().is_none());
    assert_eq!(read(&live, keys[1]), b"committed");
}

#[test]
fn delayed_arm_cannot_include_a_write_while_excluding_its_dependency() {
    let (e, c, a) = setup();
    let b = LiveStore::open(e.clone(), "main/").unwrap();
    let result = c.fork_global(
        "late",
        None,
        |_| panic!(),
        |step, id, reply| {
            match step {
                CutStep::Arm => reply(&a.arm_cut(id, Arc::new(|| Some(true)))?),
                CutStep::Flip => {
                    create(&a, "main/indices/logs", b"prerequisite");
                    assert_eq!(read(&b, "main/indices/logs"), b"prerequisite");
                    let held = e.hold_next(S3Op::Put, 1);
                    std::thread::scope(|s| {
                        let pending = s.spawn(|| create(&b, "main/indices/orders", b"dependent"));
                        assert!(held[0].wait_arrived(std::time::Duration::from_secs(5)));
                        // The RPC timed out before the decision. Only its handler runs now.
                        b.arm_cut(id, Arc::new(|| Some(true))).unwrap();
                        held[0].release(oss_blob::emulator::hold::Release::Land);
                        pending.join().unwrap();
                    });
                }
                CutStep::Report => {
                    reply(&a.cut_report(id)?);
                    reply(&b.cut_report(id)?);
                }
                CutStep::Finish => {
                    a.finish_cut(id);
                    b.finish_cut(id);
                }
            }
            Ok(())
        },
    );
    if result.is_ok() {
        let view = c.mount("late").unwrap();
        assert!(
            view.head("indices/orders").unwrap().is_none()
                || view.head("indices/logs").unwrap().is_some(),
            "orphaned dependent publication"
        );
    }
    assert_eq!(result, Err(BlobError::Conflict));
    assert!(c.mount("late").is_err());
}

#[test]
fn malformed_arm_cannot_authorize_later_receipts() {
    let (_, c, p) = setup();
    let r = c.fork_global(
        "bad",
        None,
        |_| panic!(),
        |step, id, reply| {
            match step {
                CutStep::Arm => {
                    let mut frame = p.arm_cut(id, Arc::new(|| Some(false)))?;
                    frame.extend([255; 18]);
                    reply(&frame);
                    create(&p, "main/indices/logs", b"unverified");
                }
                CutStep::Flip => {}
                CutStep::Report => reply(&p.cut_report(id)?),
                CutStep::Finish => p.finish_cut(id),
            }
            Ok(())
        },
    );
    assert_eq!(r, Err(BlobError::Conflict));
    assert!(c.mount("bad").is_err());
}
