//! docs/specs/alerting/SPEC.md, slice 2: a tenant's monitors over the three
//! backends, with exact request counts and the registry's follow-through.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_blob::S3Op::{Delete, Get, Put};
use oss_format::{MAX_MONITORS, MonitorEntry, MonitorIndex, monitor_index_key};
use oss_meta::{
    AlertRegistry, MetaError, MonitorDeleted, MonitorPut, Monitors, PutGuard, PutOutcome,
    PutRefusal,
};
use oss_testkit::budget;

use crate::descriptors::probe::Quirky;
use crate::descriptors::{BASE, Backend, Kind, all, counted};

fn monitors(b: &Backend, tenant: &str) -> Monitors {
    Monitors::new(&b.store, BASE, tenant).unwrap()
}

fn registry(b: &Backend) -> AlertRegistry {
    AlertRegistry::new(std::sync::Arc::clone(&b.store), BASE).unwrap()
}

fn put(m: &Monitors, id: &str, body: &str, enabled: bool) {
    m.put(
        id,
        body.as_bytes(),
        enabled,
        "period:1:MINUTES",
        1_000,
        PutGuard::Any,
    )
    .unwrap();
}

fn stored(outcome: PutOutcome) -> MonitorPut {
    match outcome {
        PutOutcome::Stored(p) => p,
        PutOutcome::Refused(why) => panic!("refused: {why:?}"),
    }
}

fn read(m: &Monitors, id: &str) -> Option<String> {
    let mut buf = vec![0u8; 4096];
    m.get(id, &mut buf)
        .unwrap()
        .map(|(_, n)| String::from_utf8(buf[..n].to_vec()).unwrap())
}

#[test]
fn a_monitor_is_put_read_replaced_and_deleted() {
    for b in all() {
        let m = monitors(&b, "acme");
        assert_eq!(read(&m, "m1"), None);
        let first = stored(
            m.put(
                "m1",
                b"{\"a\":1}",
                false,
                "period:1:MINUTES",
                5,
                PutGuard::Any,
            )
            .unwrap(),
        );
        assert!(!first.replaced);
        assert_eq!((first.version, first.seq_no), (1, 1));
        assert_eq!(read(&m, "m1").unwrap(), "{\"a\":1}");
        let second = stored(
            m.put(
                "m1",
                b"{\"a\":2}",
                false,
                "period:5:MINUTES",
                6,
                PutGuard::Any,
            )
            .unwrap(),
        );
        assert!(second.replaced);
        assert_eq!((second.version, second.seq_no), (2, 2));
        let mut buf = vec![0u8; 64];
        let (entry, n) = m.get("m1", &mut buf).unwrap().unwrap();
        assert_eq!(&buf[..n], b"{\"a\":2}");
        assert_eq!(
            (entry.schedule.as_str(), entry.updated_ms),
            ("period:5:MINUTES", 6)
        );
        assert_eq!(m.delete("m1").unwrap().map(|e| e.version), Some(2));
        assert!(m.delete("m1").unwrap().is_none());
        assert_eq!(read(&m, "m1"), None);
        assert!(m.index().unwrap().is_empty());
    }
}

#[test]
fn a_replaced_or_deleted_body_leaves_no_blob_behind() {
    for b in all() {
        let m = monitors(&b, "acme");
        put(&m, "m1", "one", false);
        let (_, sent) = counted(b.meter(), || put(&m, "m1", "two", false));
        assert!(
            sent.iter().any(|(op, _)| *op == Delete),
            "{:?} {sent:?}",
            b.kind
        );
        let (_, sent) = counted(b.meter(), || {
            m.delete("m1").unwrap();
        });
        assert!(
            sent.iter().any(|(op, _)| *op == Delete),
            "{:?} {sent:?}",
            b.kind
        );
    }
}

#[test]
fn require_absent_refuses_a_present_id_and_leaves_no_blob() {
    for b in all() {
        let m = monitors(&b, "acme");
        put(&m, "m1", "one", false);
        let out = m
            .put("m1", b"two", false, "p", 1, PutGuard::Absent)
            .unwrap();
        assert_eq!(
            out,
            PutOutcome::Refused(PutRefusal::AlreadyExists),
            "{:?}",
            b.kind
        );
        assert_eq!(read(&m, "m1").unwrap(), "one");
    }
}

#[test]
fn a_put_of_a_disabled_monitor_costs_one_read_and_two_writes() {
    for b in all() {
        let m = monitors(&b, "acme");
        let (_, sent) = counted(b.meter(), || put(&m, "m1", "x", false));
        if b.kind == Kind::Fs {
            continue;
        }
        // Read the index, write the body, create the index; the tenant has
        // no enabled monitor, so the registry is asked only to remove (the
        // shard read finds no entry and stops).
        let own = [(Get, 2), (Put, 2)];
        assert_eq!(sent, own, "{:?}", b.kind);
        if b.kind == Kind::Emulator {
            budget::check(
                "alerting.monitor_put.requests",
                sent.iter().map(|(_, n)| n).sum(),
                "a put",
            );
        }
    }
}

#[test]
fn an_enabled_put_registers_the_tenant_with_one_shard_read_and_swap() {
    for b in all() {
        let m = monitors(&b, "acme");
        let r = registry(&b);
        assert!(!r.is_registered("acme").unwrap());
        let (_, sent) = counted(b.meter(), || put(&m, "m1", "x", true));
        assert!(r.is_registered("acme").unwrap(), "{:?}", b.kind);
        if b.kind == Kind::Emulator {
            // index read, body put, index create, shard read, the in-use
            // marker's read and create (the first tenant ever), shard create.
            assert_eq!(sent, [(Get, 3), (Put, 4)], "{:?}", b.kind);
        }
    }
}

#[test]
fn deleting_the_last_enabled_monitor_removes_the_tenant_but_not_while_another_is_enabled() {
    for b in all() {
        let m = monitors(&b, "acme");
        let r = registry(&b);
        put(&m, "m1", "x", true);
        put(&m, "m2", "y", true);
        assert!(m.delete("m1").unwrap().is_some());
        assert!(r.is_registered("acme").unwrap(), "{:?}", b.kind);
        assert!(m.delete("m2").unwrap().is_some());
        assert!(!r.is_registered("acme").unwrap(), "{:?}", b.kind);
    }
}

#[test]
fn disabling_the_last_enabled_monitor_removes_the_tenant_and_enabling_adds_it_back() {
    for b in all() {
        let m = monitors(&b, "acme");
        let r = registry(&b);
        put(&m, "m1", "x", true);
        put(&m, "m1", "x", false);
        assert!(!r.is_registered("acme").unwrap(), "{:?}", b.kind);
        put(&m, "m1", "x", true);
        assert!(r.is_registered("acme").unwrap(), "{:?}", b.kind);
        // A disabled monitor beside an enabled one keeps the tenant.
        put(&m, "m2", "y", false);
        assert!(r.is_registered("acme").unwrap(), "{:?}", b.kind);
    }
}

#[test]
fn tenants_keep_their_own_monitors_and_share_a_shard() {
    for b in all() {
        let a = monitors(&b, "acme");
        let z = monitors(&b, "zenith");
        put(&a, "m1", "a-body", true);
        put(&z, "m1", "z-body", true);
        assert_eq!(read(&a, "m1").unwrap(), "a-body");
        assert_eq!(read(&z, "m1").unwrap(), "z-body");
        let r = registry(&b);
        assert!(r.is_registered("acme").unwrap() && r.is_registered("zenith").unwrap());
    }
}

#[test]
fn a_body_over_its_bound_or_an_invalid_id_sends_nothing() {
    for b in all() {
        let m = monitors(&b, "acme");
        let (_, sent) = counted(b.meter(), || {
            let big = vec![b'x'; oss_format::MAX_MONITOR_BYTES + 1];
            assert!(matches!(
                m.put("m1", &big, true, "p", 1, PutGuard::Any),
                Err(MetaError::InvalidArgument(_))
            ));
        });
        assert!(sent.is_empty(), "{:?}", b.kind);
        assert!(Monitors::new(&b.store, BASE, "a/b").is_err());
        assert!(Monitors::new(&b.store, "no-slash", "acme").is_err());
    }
}

#[test]
fn a_bad_id_leaves_no_body_behind() {
    for b in all() {
        let m = monitors(&b, "acme");
        let out = m.put("a/b", b"x", true, "p", 1, PutGuard::Any);
        assert!(matches!(out, Err(MetaError::Format(_))), "{:?}", b.kind);
        assert!(m.index().unwrap().is_empty());
    }
}

#[test]
fn a_body_that_does_not_fit_the_callers_buffer_is_an_error() {
    let b = &all()[0];
    let m = monitors(b, "acme");
    put(&m, "m1", "0123456789", false);
    assert!(m.get("m1", &mut [0u8; 4]).is_err());
}

#[test]
fn the_index_names_every_monitor_with_its_flag_and_schedule() {
    for b in all() {
        let m = monitors(&b, "acme");
        put(&m, "m1", "x", true);
        put(&m, "m2", "y", false);
        let index = m.index().unwrap();
        assert_eq!(index.len(), 2, "{:?}", b.kind);
        assert!(index.any_enabled());
        assert!(index.get("m1").unwrap().enabled && !index.get("m2").unwrap().enabled);
        assert_eq!(index.get("m2").unwrap().schedule, "period:1:MINUTES");
        assert_eq!(index.version, 2);
    }
}

#[test]
fn a_body_of_exactly_the_bound_is_stored() {
    let b = &all()[0];
    let m = monitors(b, "acme");
    let body = vec![b'x'; oss_format::MAX_MONITOR_BYTES];
    m.put("m1", &body, false, "p", 1, PutGuard::Any).unwrap();
    let mut buf = vec![0u8; oss_format::MAX_MONITOR_BYTES];
    let (_, n) = m.get("m1", &mut buf).unwrap().unwrap();
    assert_eq!(n, oss_format::MAX_MONITOR_BYTES);
}

#[test]
fn a_disabled_put_beside_an_enabled_monitor_does_not_touch_the_registry() {
    for b in all() {
        if b.kind == Kind::Fs {
            continue;
        }
        let m = monitors(&b, "acme");
        put(&m, "m1", "x", true);
        let (_, sent) = counted(b.meter(), || put(&m, "m2", "y", false));
        // Index read, body write, index swap: no shard read, no index re-read.
        assert_eq!(sent, [(Get, 1), (Put, 2)], "{:?}", b.kind);
    }
}

fn emulator_budget(b: &Backend, key: &str, sent: &[(oss_blob::S3Op, u64)], what: &str) {
    if b.kind == Kind::Emulator {
        budget::check(key, sent.iter().map(|(_, n)| n).sum(), what);
    }
}

#[test]
fn a_replacing_put_a_delete_and_a_get_have_exact_request_counts() {
    for b in all() {
        if b.kind == Kind::Fs {
            continue;
        }
        let m = monitors(&b, "acme");
        put(&m, "m1", "one", false);
        // Index read, new body, index swap, old body's delete, then the
        // registry's removal check (one shard read).
        let (_, sent) = counted(b.meter(), || put(&m, "m1", "two", false));
        assert_eq!(sent, [(Get, 2), (Put, 2), (Delete, 1)], "{:?}", b.kind);
        emulator_budget(&b, "alerting.monitor_replace.requests", &sent, "a replace");
        let mut buf = vec![0u8; 64];
        let (_, sent) = counted(b.meter(), || {
            m.get("m1", &mut buf).unwrap();
        });
        assert_eq!(sent, [(Get, 2)], "{:?}", b.kind);
        emulator_budget(&b, "alerting.monitor_get.requests", &sent, "a get");
        // Index read and swap, the body's delete, the shard read.
        let (_, sent) = counted(b.meter(), || {
            m.delete("m1").unwrap();
        });
        assert_eq!(sent, [(Get, 2), (Put, 1), (Delete, 1)], "{:?}", b.kind);
        emulator_budget(&b, "alerting.monitor_delete.requests", &sent, "a delete");
    }
}

/// Another writer's enabled put lands after the delete's index swap and
/// before its shard read: the removal's question sees it and the tenant
/// stays registered.
#[test]
fn a_put_landing_before_the_removals_shard_read_keeps_the_tenant() {
    let key = monitor_index_key(BASE, "acme").unwrap();
    let store = Arc::new(Quirky::hooked(move |inner| {
        let mut buf = vec![0u8; oss_format::MAX_MONITOR_INDEX_BYTES];
        let read = inner.read_register(&key, &mut buf).unwrap().unwrap();
        let mut index = MonitorIndex::parse(&buf[..read.len]).unwrap();
        index
            .insert(
                "m2",
                MonitorEntry {
                    content: "theirs".to_owned(),
                    enabled: true,
                    schedule: "period:1:MINUTES".to_owned(),
                    updated_ms: 1,
                    version: 1,
                    seq_no: 1,
                    delegates: Vec::new(),
                },
            )
            .unwrap();
        let n = index.write(&mut buf).unwrap();
        inner
            .swap_register(&key, read.generation, &buf[..n])
            .unwrap();
    }));
    let dynamic: Arc<dyn BlobStore> = Arc::clone(&store) as Arc<dyn BlobStore>;
    let m = Monitors::new(&dynamic, BASE, "acme").unwrap();
    let r = AlertRegistry::new(Arc::clone(&dynamic), BASE).unwrap();
    put(&m, "m1", "x", true);
    assert!(r.is_registered("acme").unwrap());
    // Requests of the delete: index read, index swap, body delete, then the
    // registry's shard read, where the hook runs first.
    store.arm(4);
    assert!(m.delete("m1").unwrap().is_some());
    assert!(m.index().unwrap().get("m2").unwrap().enabled);
    assert!(r.is_registered("acme").unwrap());
}

#[test]
fn a_full_index_refuses_a_new_monitor_and_leaves_no_body() {
    let b = &all()[0];
    let m = monitors(b, "acme");
    for i in 0..MAX_MONITORS {
        put(&m, &format!("m{i}"), "x", false);
    }
    let out = m.put("extra", b"x", false, "p", 1, PutGuard::Any);
    assert!(matches!(out, Err(MetaError::Format(_))), "{out:?}");
    assert_eq!(m.index().unwrap().len(), MAX_MONITORS);
    // A replacement of an existing id still lands.
    m.put("m0", b"y", false, "p", 1, PutGuard::Any).unwrap();
}

#[test]
fn a_guarded_put_refuses_for_a_missing_id_or_a_stale_seq_no_and_writes_nothing() {
    for b in all() {
        let m = monitors(&b, "acme");
        let new = |m: &Monitors, guard| m.put("m1", b"x", false, "p", 1, guard).unwrap();
        // A replacement of an id that is not there.
        let none = PutGuard::Exists { if_seq_no: None };
        assert_eq!(new(&m, none), PutOutcome::Refused(PutRefusal::NotFound));
        assert!(m.index().unwrap().is_empty(), "{:?}", b.kind);
        let first = stored(new(&m, PutGuard::Absent));
        // The seq_no it was written at must be the one the caller names.
        let stale = PutGuard::Exists {
            if_seq_no: Some(first.seq_no + 1),
        };
        assert_eq!(new(&m, stale), PutOutcome::Refused(PutRefusal::Conflict));
        assert_eq!(m.index().unwrap().version, 1, "{:?}", b.kind);
        let right = PutGuard::Exists {
            if_seq_no: Some(first.seq_no),
        };
        let second = stored(new(&m, right));
        assert_eq!((second.version, second.seq_no), (2, 2), "{:?}", b.kind);
        // A put of another monitor moves the index, not this one's entry.
        let other = stored(m.put("m2", b"y", false, "p", 1, PutGuard::Any).unwrap());
        assert_eq!((other.version, other.seq_no), (1, 3), "{:?}", b.kind);
        let entry = m.index().unwrap().get("m1").cloned().unwrap();
        assert_eq!((entry.version, entry.seq_no), (2, 2), "{:?}", b.kind);
    }
}

fn put_workflow(m: &Monitors, id: &str, delegates: &[&str], guard: PutGuard) -> PutOutcome {
    let delegates: Vec<String> = delegates.iter().map(|d| (*d).to_owned()).collect();
    m.put_entry(
        id,
        b"{\"w\":1}",
        (false, "period:1:MINUTES", &delegates),
        1_000,
        guard,
    )
    .unwrap()
}

// docs/specs/alerting-workflows AC-1, AC-2: a workflow names monitors, and a
// monitor a workflow names cannot be deleted, all inside the one index swap.
#[test]
fn a_workflow_needs_monitor_delegates_and_pins_them_against_deletion() {
    for b in all() {
        let m = monitors(&b, "acme");
        put(&m, "m1", "{}", false);
        put(&m, "m2", "{}", false);
        assert_eq!(
            put_workflow(&m, "w0", &["m1", "nope"], PutGuard::Any),
            PutOutcome::Refused(PutRefusal::BadDelegate)
        );
        stored(put_workflow(&m, "w1", &["m1", "m2"], PutGuard::Absent));
        assert_eq!(
            put_workflow(&m, "w2", &["w1"], PutGuard::Any),
            PutOutcome::Refused(PutRefusal::BadDelegate)
        );
        assert!(m.index().unwrap().get("w1").unwrap().is_workflow());
        // Each kind is invisible to the other's put and delete.
        assert_eq!(
            m.put(
                "w1",
                b"{}",
                false,
                "period:1:MINUTES",
                1,
                PutGuard::Exists { if_seq_no: None }
            )
            .unwrap(),
            PutOutcome::Refused(PutRefusal::NotFound)
        );
        assert_eq!(
            m.delete_kind("w1", false, false).unwrap(),
            MonitorDeleted::Missing
        );
        assert_eq!(
            m.delete_kind("m1", true, false).unwrap(),
            MonitorDeleted::Missing
        );
        assert_eq!(
            m.delete_kind("m1", false, false).unwrap(),
            MonitorDeleted::InUse(vec!["w1".to_owned()])
        );
        assert!(read(&m, "m1").is_some());
        // A second workflow shares m1: deleting w1 with its delegates is refused whole.
        stored(put_workflow(&m, "w3", &["m1"], PutGuard::Any));
        assert_eq!(
            m.delete_kind("w1", true, true).unwrap(),
            MonitorDeleted::InUse(vec!["m1".to_owned()])
        );
        assert!(read(&m, "w1").is_some());
        // Without the delegates the workflow goes and the monitors stay.
        let MonitorDeleted::Removed(old, with) = m.delete_kind("w1", true, false).unwrap() else {
            panic!("removed")
        };
        assert!(old.is_workflow() && with.is_empty());
        assert!(read(&m, "w1").is_none() && read(&m, "m2").is_some());
        // Alone, w3 takes m1 with it; m2 is still its own monitor.
        let MonitorDeleted::Removed(_, with) = m.delete_kind("w3", true, true).unwrap() else {
            panic!("removed")
        };
        assert_eq!(with, ["m1"]);
        assert!(read(&m, "m1").is_none() && read(&m, "m2").is_some());
        assert!(m.delete_kind("m2", false, false).unwrap().is_removed());
    }
}
