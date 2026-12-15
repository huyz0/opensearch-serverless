//! Process and boot recovery under failures.
use super::*;
fn setup() -> (Arc<crate::Emulator>, LiveStore, String) {
    let e = Arc::new(crate::Emulator::new(16 << 20, 17));
    LiveStore::initialize(&*e, "main/").unwrap();
    let mut live = LiveStore::open(e.clone(), "main/").unwrap();
    let id = token().unwrap();
    live.process = Some(Arc::new(Process {
        id: id.clone(),
        serial: Mutex::default(),
        budget: std::sync::OnceLock::new(),
    }));
    (e, live, id)
}
#[test]
fn recovery_orders_a_delayed_policy_cas_before_reopening() {
    let (e, live, id) = setup();
    let a = live.access();
    let key = "main/cluster/config/settings";
    assert!(live.is_supervised());
    assert!(live.create_register(key, b"unauthorized").is_err());
    // A policy key outside the journal still takes the supervised path.
    let roles = "main/security/roles/_version";
    assert!(live.create_register(roles, b"unauthorized").is_err());
    assert!(e.head(roles).unwrap().is_none());
    let owner = a.fence(Duration::ZERO).unwrap();
    assert!(
        a.policy_swap(key, &live, 0, b"pending", || Err(BlobError::Unavailable))
            .is_err()
    );
    e.fail_next(crate::S3Op::Get, 1);
    assert!(a.retire_child(&id).is_err());
    assert!(!a.accepting().unwrap());
    a.retire_child(&id).unwrap();
    assert!(a.accepting().unwrap());
    let mut buf = [0; 16];
    let seen = live.read_register(key, &mut buf).unwrap().unwrap();
    assert_eq!(&buf[..seen.len], b"pending");
    let live = on_boot(&live, "replacement", &token().unwrap());
    let next = live.access().fence(Duration::ZERO).unwrap();
    drop(owner);
    assert!(!a.accepting().unwrap());
    assert!(matches!(
        live.swap_register(key, seen.generation, b"revoked")
            .unwrap(),
        SwapOutcome::Applied(_)
    ));
    drop(next);
    let writer = LiveStore::open(e, "main/").unwrap();
    assert!(matches!(
        writer.create_register(key, b"pending").unwrap(),
        SwapOutcome::Conflict(_)
    ));
    let read = writer.read_register(key, &mut buf).unwrap().unwrap();
    assert_eq!(&buf[..read.len], b"revoked");
}
#[test]
fn supervised_publication_and_paged_retirement_preserve_other_hosts() {
    let (e, live, id) = setup();
    let key = "main/indices/logs";
    let SwapOutcome::Applied(g) = live.create_register(key, b"a").unwrap() else {
        panic!()
    };
    let n = e.meter().total();
    live.swap_register(key, g, b"b").unwrap();
    assert_eq!(e.meter().total() - n, 1);
    let a = live.access();
    let epoch = token().unwrap();
    let other = LiveStore::open(e.clone(), "main/").unwrap().access();
    let survivor = other.output().unwrap();
    a.update(|p| {
        // ALLOC: one test directory with a single page.
        p.data.push_str(&format!("@{epoch}:1\n"));
        Ok(())
    })
    .unwrap();
    let mut ticket = a.reserve().unwrap();
    a.paged_join(&mut ticket, &a.tag("+test".into()), |_| Ok(()))
        .unwrap();
    assert_eq!(a.status().unwrap().registrations, 2);
    assert!(a.set("dev", "logs", "u", None, Duration::ZERO).is_err());
    a.retire_child(&id).unwrap();
    assert_eq!(a.status().unwrap().registrations, 1);
    assert!(!other.accepting().unwrap());
    drop(survivor);
    assert!(other.accepting().unwrap());
    drop(ticket);
    a.retire_child(&id).unwrap();
    assert_eq!(a.status().unwrap().registrations, 0);
}

fn on_boot(source: &LiveStore, host: &str, boot: &str) -> LiveStore {
    let a = source.access();
    let mut id = token().unwrap();
    id.push_str(&a.enroll(host, boot).unwrap());
    let mut child = source.clone();
    child.process = Some(Arc::new(Process {
        id,
        serial: Mutex::default(),
        budget: std::sync::OnceLock::new(),
    }));
    child
}

#[test]
fn reboot_reaps_only_the_previous_kernel_and_resumes_after_failure() {
    let e = Arc::new(crate::Emulator::new(32 << 20, 13));
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let live = LiveStore::open(e.clone(), "main/").unwrap().recoverable();
    live.fork("dev", None, |_| panic!()).unwrap();
    let a = live.access();
    let boot = token().unwrap();
    let first = on_boot(&live, "one", &boot);
    let mount = first.mount("dev").unwrap();
    let g = first.access().output().unwrap();
    let second = on_boot(&live, "one", &boot);
    let g2 = second.access().output().unwrap();
    let other = on_boot(&live, "two", &boot);
    let survivor = other.access().output().unwrap();
    assert_eq!(a.status().unwrap().registrations, 3);
    assert!(a.set("dev", "logs", "sam", None, Duration::ZERO).is_err());
    assert!(a.recover_host("one").is_err());
    assert_eq!(a.status().unwrap().registrations, 3);
    live.retire("dev").unwrap();
    assert!(live.purge("dev").is_err());
    let new = token().unwrap();
    e.fail_next(crate::S3Op::Put, 1);
    assert!(a.enroll("one", &new).is_err());
    assert!(!a.accepting().unwrap());
    let scope = a.enroll("one", &new).unwrap();
    assert_eq!(a.enroll("one", &new).unwrap(), scope);
    assert_eq!(a.status().unwrap().registrations, 1);
    assert!(!a.accepting().unwrap());
    live.purge("dev").unwrap();
    drop(survivor);
    let replacement = on_boot(&live, "one", &new);
    let active = replacement.access().output().unwrap();
    drop((mount, g, g2));
    assert_eq!(a.status().unwrap().registrations, 1);
    drop(active);
    assert!(a.accepting().unwrap());
}

#[test]
fn termination_requires_evidence_and_recovers_a_pending_policy() {
    let (e, live, _) = setup();
    let a = live.access();
    let boot = token().unwrap();
    let child = on_boot(&live, "gone", &boot).access();
    let owner = child.fence(Duration::ZERO).unwrap();
    let key = "main/security/roles/_version";
    assert!(
        child
            .policy_swap(key, &live, 0, b"pending", || Err(BlobError::Unavailable))
            .is_err()
    );
    // ALLOC: one test receipt per deployment.
    let receipt = &format!("main/branch-live-v1-terminated/{}/gone", a.deployment_id());
    e.put(
        "main/branch-live-v1-terminated/old/gone",
        &mut crate::SliceSource::new(b""),
        &mut [0; 64],
    )
    .unwrap();
    assert!(a.recover_host("../gone").is_err());
    assert!(a.recover_host("gone").is_err());
    e.put(
        receipt,
        &mut crate::SliceSource::new(b"invalid"),
        &mut [0; 64],
    )
    .unwrap();
    assert!(a.recover_host("gone").is_err());
    assert_eq!(a.status().unwrap().phase, "exclusive");
    e.put(receipt, &mut crate::SliceSource::new(b""), &mut [0; 64])
        .unwrap();
    assert!(a.enroll("gone", &token().unwrap()).is_err());
    a.recover_host("gone").unwrap();
    let mut buf = [0; 7];
    e.read_register(key, &mut buf).unwrap().unwrap();
    assert_eq!(&buf, b"pending");
    assert!(a.accepting().unwrap());
    let later = a.fence(Duration::ZERO).unwrap();
    a.recover_host("gone").unwrap();
    assert!(a.enroll("gone", &boot).is_err());
    drop(owner);
    assert!(!a.accepting().unwrap());
    drop(later);
}

#[test]
fn racing_reboot_helpers_converge_and_late_cleanup_cannot_reap_a_replacement() {
    let (e, live, _) = setup();
    let a = live.access();
    let old = on_boot(&live, "worker", &token().unwrap())
        .access()
        .output()
        .unwrap();
    let boot = token().unwrap();
    let hold = e.hold_next(crate::S3Op::Put, 1);
    std::thread::scope(|scope| {
        let delayed = scope.spawn(|| a.enroll("worker", &boot));
        assert!(hold[0].wait_arrived(Duration::from_secs(5)));
        let first = a.enroll("worker", &boot).unwrap();
        let active = on_boot(&live, "worker", &boot).access().output().unwrap();
        hold[0].release(crate::emulator::hold::Release::Land);
        assert_eq!(delayed.join().unwrap().unwrap(), first);
        drop(old);
        assert_eq!(a.status().unwrap().registrations, 1);
        drop(active);
    });
}

#[test]
fn peer_fences_a_paused_source_before_the_late_intent_can_land() {
    use crate::{S3Op, emulator::hold::Release};
    let (e, live, _) = setup();
    let peer = LiveStore::open(e.clone(), "main/").unwrap().access();
    let key = "main/security/roles/_version";
    let owner = live.access().fence(Duration::ZERO).unwrap();
    let hold = e.hold_next(S3Op::Put, 1);
    std::thread::scope(|scope| {
        let late = scope.spawn(|| live.create_register(key, b"late"));
        assert!(hold[0].wait_arrived(Duration::from_secs(5)));
        let early = peer.output();
        e.advance_clock(120_000);
        let recovered = peer.output();
        hold[0].release(Release::Land);
        let result = late.join().unwrap();
        assert!(early.is_err());
        assert!(recovered.is_ok());
        assert!(result.is_err());
        assert!(live.read_register(key, &mut [0; 8]).unwrap().is_none());
    });
    assert!(live.access().fence(Duration::ZERO).is_err());
    drop(owner);
    drop(live.access().fence(Duration::ZERO).unwrap());
}

#[test]
fn peer_replays_recorded_policy_and_fences_late_target_and_cleanup() {
    use crate::{S3Op, SliceSource, emulator::hold::Release};
    let (e, live, _) = setup();
    let remote = on_boot(&live, "peer", &token().unwrap());
    let peer = remote.access();
    let key = "main/security/internalusers/_version";
    let blob = "main/security/internalusers/blob-abc";
    let owner = live.access().fence(Duration::ZERO).unwrap();
    assert!(owner.policy_current());
    let observed = peer.status().unwrap().generation;
    assert!(peer.recover_policy(0).is_err());
    live.put(blob, &mut SliceSource::new(b"user"), &mut [0; 32])
        .unwrap();
    let hold = e.hold_next(S3Op::Put, 2);
    std::thread::scope(|scope| {
        let late = scope.spawn(|| live.create_register(key, b"abc"));
        assert!(hold[0].wait_arrived(Duration::from_secs(5)));
        hold[0].release(Release::Land);
        assert!(hold[1].wait_arrived(Duration::from_secs(5)));
        let recovered = peer.recover_policy(observed);
        hold[1].release(Release::Land);
        assert!(matches!(late.join().unwrap(), Ok(SwapOutcome::Conflict(_))));
        recovered.unwrap();
    });
    assert!(!owner.policy_current());
    assert!(live.delete(blob).is_err());
    assert!(live.delete_many(&[blob]).is_err());
    assert!(e.head(blob).unwrap().is_some());
    let mut bytes = [0; 16];
    let read = e.read_register(key, &mut bytes).unwrap().unwrap();
    assert_eq!(&bytes[..read.len], b"abc");
    let replacement = peer.fence(Duration::ZERO).unwrap();
    assert!(peer.recover_policy(observed).is_err());
    assert!(live.swap_register(key, read.generation, b"late").is_err());
    assert!(live.delete_register(key, read.generation).is_err());
    assert!(
        live.put(key, &mut SliceSource::new(b"late"), &mut [0; 32])
            .is_err()
    );
    assert!(
        live.create_if_absent(key, &mut SliceSource::new(b"late"), &mut [0; 32])
            .is_err()
    );
    remote
        .swap_register(key, read.generation, b"revoked")
        .unwrap();
    drop(owner);
    assert!(replacement.policy_current());
    drop(replacement);
    assert!(peer.accepting().unwrap());
    let read = e.read_register(key, &mut bytes).unwrap().unwrap();
    assert_eq!(&bytes[..read.len], b"revoked");
}

#[test]
fn peer_resumes_a_lost_takeover_without_releasing_live_gateways() {
    use crate::S3Op;
    let (e, live, _) = setup();
    let peer = LiveStore::open(e.clone(), "main/").unwrap().access();
    let writer = live.access();
    let first = writer.fence(Duration::ZERO).unwrap();
    let observed = peer.status().unwrap().generation;
    e.lose_response_next(S3Op::Put, 1);
    assert!(peer.recover_policy(observed).is_err());
    assert_eq!(peer.status().unwrap().phase, "recovering");
    let active = peer.output().unwrap();
    drop(first);
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| writer.fence(Duration::from_secs(5)));
        let start = Instant::now();
        let observed = loop {
            let status = peer.status().unwrap();
            if status.phase == "exclusive" {
                break status.generation;
            }
            assert!(start.elapsed() < Duration::from_secs(4));
            std::thread::yield_now();
        };
        assert!(
            live.create_register("main/cluster/config/settings", b"early")
                .is_err()
        );
        peer.recover_policy(observed).unwrap();
        assert!(waiting.join().unwrap().is_err());
    });
    assert!(peer.output().is_err());
    let status = peer.status().unwrap();
    assert_eq!((status.phase, status.registrations), ("draining", 1));
    drop(active);
    let plain = peer.fence(Duration::ZERO).unwrap();
    assert!(
        writer
            .recover_policy(peer.status().unwrap().generation)
            .is_err()
    );
    drop(plain);
    assert!(peer.accepting().unwrap());
}

#[test]
fn future_policy_generations_never_become_pending() {
    let (e, live, _) = setup();
    let key = "main/cluster/config/settings";
    let a = live.access();
    let owner = a.fence(Duration::ZERO).unwrap();
    let SwapOutcome::Applied(generation) = live.create_register(key, b"first").unwrap() else {
        panic!()
    };
    assert!(matches!(
        live.swap_register(key, generation.saturating_add(1), b"future")
            .unwrap(),
        SwapOutcome::Conflict(_)
    ));
    let peer = LiveStore::open(e.clone(), "main/").unwrap().access();
    peer.recover_policy(peer.status().unwrap().generation)
        .unwrap();
    assert!(peer.accepting().unwrap());
    assert!(!owner.policy_current());
    let mut buf = [0; 16];
    assert_eq!(
        live.read_register(key, &mut buf)
            .unwrap()
            .unwrap()
            .generation,
        generation
    );
    assert_eq!(&buf[..5], b"first");
}

#[test]
fn malformed_managed_owners_cannot_trigger_takeover() {
    let (e, live, id) = setup();
    let a = live.access();
    // ALLOC: two invalid single-line owner records with one valid field each.
    for invalid in [format!("!pbad.{id}\n"), format!("?p{id}.bad\n")] {
        let g = e
            .read_register(&a.key, &mut [0; 128])
            .unwrap()
            .map_or(0, |r| r.generation);
        let SwapOutcome::Applied(next) = e.swap_register(&a.key, g, invalid.as_bytes()).unwrap()
        else {
            panic!()
        };
        assert!(a.status().is_err());
        assert!(a.recover_policy(next).is_err());
        assert!(a.output().is_err());
    }
}

#[test]
fn takeover_waits_for_both_quiet_periods() {
    let (e, live, _) = setup();
    let a = live.access();
    let owner = a.fence(Duration::ZERO).unwrap();
    assert!(!a.stalled().unwrap());
    e.advance_clock(59_999);
    assert!(!a.stalled().unwrap());
    e.advance_clock(1);
    assert!(a.stalled().unwrap());
    live.create_register("main/security/roles/_version", b"new")
        .unwrap();
    e.advance_clock(59_999);
    assert!(a.output().is_err());
    assert!(owner.policy_current());
    e.advance_clock(1);
    assert!(a.stalled().unwrap());
    let before = e.meter().total();
    a.recover_policy(a.status().unwrap().generation).unwrap();
    // Status and takeover plus the pending target confirmation.
    assert_eq!(e.meter().total() - before, 8);
    assert!(!owner.policy_current());
}

#[test]
fn delayed_helper_cannot_seal_a_replacement_recovery() {
    let (e, live, _) = setup();
    let a = live.access();
    let peer = on_boot(&live, "peer", &token().unwrap());
    let first = a.fence(Duration::ZERO).unwrap();
    e.lose_response_next(crate::S3Op::Put, 1);
    assert!(a.recover_policy(a.status().unwrap().generation).is_err());
    let stale = a.load().unwrap();
    assert!(stale.data.starts_with("?p"));
    drop(first);
    let next = peer.access().fence(Duration::ZERO).unwrap();
    let key = "main/security/roles/_version";
    assert!(
        peer.access()
            .policy_swap(key, &peer, 0, b"pending", || Err(BlobError::Unavailable))
            .is_err()
    );
    e.lose_response_next(crate::S3Op::Put, 1);
    assert!(a.recover_policy(a.status().unwrap().generation).is_err());
    let current = a.status().unwrap();
    assert_eq!(current.phase, "recovering");
    a.takeover(stale).unwrap();
    assert_eq!(a.status().unwrap().generation, current.generation);
    drop(next);
    let mut buf = [0; 16];
    let seen = live.read_register(key, &mut buf).unwrap().unwrap();
    assert_eq!(&buf[..seen.len], b"pending");
}

#[test]
fn a_gateway_helping_a_writer_must_reserve_the_redo_buffers() {
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};
    let (e, live, _) = setup();
    let gateway = LiveStore::open(e.clone(), "main/").unwrap();
    let owner = live.access().fence(Duration::ZERO).unwrap();
    let bytes = 2 * REDO;
    let budget = MemoryBudget::new(
        &BudgetConfig::new(bytes)
            .with_pool(Pool::RequestBodies, bytes)
            .unwrap(),
    );
    let a = gateway.access().budgeted(&budget);
    let held = budget.try_reserve(Pool::RequestBodies, 1).unwrap();
    e.advance_clock(60_000);
    assert!(matches!(a.output(), Err(BlobError::Unavailable)));
    assert_eq!(a.status().unwrap().phase, "recovering");
    assert!(!owner.policy_current());
    drop(held);
    drop(a.output().unwrap());
    assert_eq!(a.status().unwrap().phase, "open");
    assert!(budget.try_reserve(Pool::RequestBodies, bytes).is_ok());
}

#[test]
fn supervised_policy_proposals_respect_size_and_owner_boundaries() {
    let (e, live, _) = setup();
    let a = live.access();
    let owner = a.fence(Duration::ZERO).unwrap();
    assert!(live.process.as_ref().unwrap().arm("wrong").is_err());
    let key = "main/security/roles/_version";
    // ALLOC: one fixture a byte past the proposal bound.
    let bytes = vec![0; REDO.saturating_sub(key.len()).saturating_sub(127)];
    assert!(a.policy_swap(key, &live, 0, &bytes, || panic!()).is_err());
    assert!(e.head(&a.redo_key()).unwrap().is_none());
    // ALLOC: one fixture exactly at the proposal bound.
    let bytes = vec![0; REDO.saturating_sub(key.len()).saturating_sub(128)];
    assert!(
        a.policy_swap(key, &live, 0, &bytes, || Ok(SwapOutcome::Applied(1)))
            .is_ok()
    );
    assert!(
        e.head("main/branch-live-v1-access-policy")
            .unwrap()
            .is_some()
    );
    assert!(live.create_register(key, b"ok").is_ok());
    drop(owner);
    assert!(a.accepting().unwrap());
}

#[test]
fn policy_keys_and_cleanup_need_a_supervisor_and_an_armed_owner() {
    assert!(policy("cluster/config/settings"));
    assert!(policy("security/roles/_version"));
    assert!(policy("shards/security/a/_version"));
    assert!(!policy("shards/security/a/other"));
    assert!(!policy("shards/logs/a/_version"));
    assert!(!policy("cluster/config/other"));
    let e = Arc::new(crate::Emulator::new(16 << 20, 19));
    LiveStore::initialize(&*e, "main/").unwrap();
    assert!(!LiveStore::open(e, "main/").unwrap().is_supervised());
    let (_, live, _) = setup();
    let blob = "main/security/roles/blob-1";
    assert_eq!(live.check_cleanup(blob), Err(BlobError::Denied));
    let owner = live.access().fence(Duration::ZERO).unwrap();
    assert!(
        live.check_cleanup(blob).is_ok(),
        "the armed owner may clean up"
    );
    drop(owner);
}

#[test]
fn a_recorded_grant_must_name_a_full_grant_id() {
    let (e, live, _) = setup();
    let a = live.access();
    for suffix in ["ab", &"g".repeat(64)] {
        let mut redo = b"o1\nmain/branch-live-v1-access-grant-".to_vec();
        redo.extend_from_slice(suffix.as_bytes());
        redo.extend_from_slice(b"\n");
        redo.extend_from_slice(&0u64.to_le_bytes());
        let key = a.redo_key();
        let generation = e
            .read_register(&key, &mut [0; 256])
            .unwrap()
            .map_or(0, |r| r.generation);
        assert!(matches!(
            e.swap_register(&key, generation, &redo).unwrap(),
            SwapOutcome::Applied(_)
        ));
        assert_eq!(a.settle("o1"), Err(BAD), "{suffix:?}");
    }
}
