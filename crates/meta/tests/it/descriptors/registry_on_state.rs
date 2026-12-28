//! docs/specs/ebs-plugin-state/SPEC.md, AC-2 to AC-5 for the schedule
//! registry and plugin jobs: their registers go through the plugin state
//! store, so on the in-memory state store the protocols hold, no register
//! request reaches the object store, and each step costs an exact count of
//! state operations.

use std::sync::Arc;

use oss_blob::state::{MemState, MeteredState, StateCounts, StateStore};
use oss_blob::{BlobStore, Emulator};
use oss_meta::{AlertRegistry, MetaError, PluginJobStore, install_plugin_state};
use oss_testkit::budget;

use crate::descriptors::{BASE, counted};

/// A blob store, and in-memory state counted into the returned counts.
fn split() -> (Arc<dyn BlobStore>, Arc<dyn StateStore>, Arc<StateCounts>) {
    let blob: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    let counts = Arc::new(StateCounts::new("memory"));
    let state: Arc<dyn StateStore> = Arc::new(MeteredState::new(
        Arc::new(MemState::new(1 << 20)),
        Arc::clone(&counts),
    ));
    (blob, state, counts)
}

fn registry(blob: &Arc<dyn BlobStore>, state: &Arc<dyn StateStore>) -> AlertRegistry {
    AlertRegistry::new(Arc::clone(blob), BASE)
        .unwrap()
        .with_state(Arc::clone(state))
}

/// Runs `work` and tells the state operations it made.
fn ops<T>(counts: &StateCounts, work: impl FnOnce() -> T) -> (T, u64) {
    let before = counts.total();
    let out = work();
    (out, counts.total().saturating_sub(before))
}

#[test]
fn a_registry_keeps_its_registers_in_the_state_store_and_none_in_the_bucket() {
    let (blob, state, counts) = split();
    let r = registry(&blob, &state);
    let ((), sent) = counted(blob.meter(), || {
        r.register("acme").unwrap();
        assert!(r.is_registered("acme").unwrap());
        assert!(r.claim("acme", "m1", 1, None).unwrap().won);
        assert!(r.unregister_unless("acme", &mut || Ok(false)).unwrap());
    });
    assert!(sent.iter().all(|(_, n)| *n == 0), "{sent:?}");
    assert!(counts.total() > 0);
}

#[test]
fn a_registration_between_the_removals_read_and_swap_keeps_the_entry() {
    let (blob, state, _) = split();
    let r = registry(&blob, &state);
    r.register("acme").unwrap();
    let mut asked = 0;
    let removed = r
        .unregister_unless("acme", &mut || {
            asked += 1;
            if asked == 1 {
                r.register("acme").unwrap();
                Ok(false)
            } else {
                Ok(true)
            }
        })
        .unwrap();
    assert!(!removed);
    assert_eq!(asked, 2);
    assert!(r.is_registered("acme").unwrap());
}

#[test]
fn of_two_claimers_of_one_slot_exactly_one_wins_and_contention_gives_up() {
    let (blob, state, _) = split();
    let r = registry(&blob, &state);
    let mut moved = false;
    let loser = r
        .claim_between("acme", "m1", 5, None, &mut || {
            if !moved {
                moved = true;
                assert!(r.claim("acme", "m1", 5, None).unwrap().won);
            }
        })
        .unwrap();
    assert!(!loser.won);
    let mut n = 5;
    let out = r.claim_between("acme", "m2", 50, None, &mut || {
        n += 1;
        assert!(r.claim("acme", "m2", n, None).unwrap().won);
    });
    assert!(matches!(out, Err(MetaError::Contended)), "{out:?}");
}

#[test]
fn a_claim_costs_a_read_and_a_create_and_a_hinted_one_a_swap() {
    let (blob, state, counts) = split();
    let r = registry(&blob, &state);
    let (first, n) = ops(&counts, || r.claim("acme", "m1", 1, None).unwrap());
    assert!(first.won);
    budget::check(
        "alerting.claim.state_ops",
        n,
        "a first claim on the state store",
    );
    let (second, n) = ops(&counts, || {
        r.claim("acme", "m1", 2, Some(first.generation)).unwrap()
    });
    assert!(second.won);
    budget::check(
        "alerting.claim_hinted.state_ops",
        n,
        "a hinted claim on the state store",
    );
}

#[test]
fn plugin_jobs_go_to_the_state_installed_for_their_blob_store() {
    let (blob, state, counts) = split();
    let _guard = install_plugin_state(&blob, Arc::clone(&state));
    let jobs = PluginJobStore::new(Arc::clone(&blob), BASE, "p-mon-monitor").unwrap();
    let ((), sent) = counted(blob.meter(), || {
        jobs.put("acme", "m1", 60, 10).unwrap();
        assert_eq!(jobs.get("acme", "m1").unwrap(), Some(60));
        assert!(jobs.registry().is_registered("acme").unwrap());
        assert!(jobs.delete("acme", "m1").unwrap());
    });
    assert!(sent.iter().all(|(_, n)| *n == 0), "{sent:?}");
    assert!(counts.total() > 0);
}

#[test]
fn monitors_and_alerts_keep_their_registers_in_the_state_store() {
    let (blob, state, _) = split();
    let m = oss_meta::Monitors::new(&blob, BASE, "acme")
        .unwrap()
        .with_state(Arc::clone(&state));
    let put = m
        .put(
            "m1",
            b"{}",
            true,
            "period:1:MINUTES",
            1,
            oss_meta::PutGuard::Any,
        )
        .unwrap();
    assert!(matches!(put, oss_meta::PutOutcome::Stored(_)));
    let mut body = [0u8; 16];
    assert_eq!(m.get("m1", &mut body).unwrap().map(|(_, n)| n), Some(2));
    let alerts = oss_meta::Alerts::new(&blob, BASE, "acme", "m1")
        .unwrap()
        .with_state(Arc::clone(&state));
    assert!(alerts.change(|_| Ok(Some(b"a".to_vec()))).unwrap());
    // The registers are in the state store; the bucket holds only the body.
    let index = oss_format::monitor_index_key(BASE, "acme").unwrap();
    let set = oss_format::alert_set_key(BASE, "acme", "m1").unwrap();
    let mut buf = vec![0u8; 1 << 20];
    for key in [&index, &set] {
        assert!(
            blob.read_register(key, &mut buf).unwrap().is_none(),
            "{key}"
        );
        assert!(state.read(key, &mut buf).unwrap().is_some(), "{key}");
    }
    assert!(registry(&blob, &state).is_registered("acme").unwrap());
    assert!(m.delete("m1").unwrap().is_some());
}

#[test]
fn a_claimed_run_with_no_alert_change_costs_three_state_operations() {
    let (blob, state, counts) = split();
    let r = registry(&blob, &state);
    let alerts = oss_meta::Alerts::new(&blob, BASE, "acme", "m1")
        .unwrap()
        .with_state(Arc::clone(&state));
    let (won, n) = ops(&counts, || {
        let won = r.claim("acme", "m1", 1, None).unwrap().won;
        assert!(!alerts.change(|_| Ok(None)).unwrap());
        won
    });
    assert!(won);
    budget::check(
        "alerting.quiet_run.state_ops",
        n,
        "a claimed run on the state store whose alerts do not change",
    );
}
