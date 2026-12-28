//! docs/specs/index-migration AC-7 on one writer: a run whose pin passes
//! its time or its blob bound fails naming the setting, and a run that
//! lost its shards stops at its next tail round rather than waiting on;
//! a resumed run sweeps the target of what the source no longer holds.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use oss_node::writer::WriterRole;
use oss_node::writer::migrate::run::{Ran, RunHooks};
use oss_node::writer::migrate::sink::RoleSink;
use oss_writer::bulk::{IdGenerator, Kind as OpKind};

use super::migrate_guard::{A, B, bulk, info, op_in, role, tenant, tenant_a};
use super::migrate_run::{kinds, load, plan};

/// Hooks that cut over at once, or wait for a signal that never comes
/// and run `on_wait` at the first wait, cancelling after `waits` waits.
struct Waiting<'a> {
    signal: bool,
    waits: Cell<u32>,
    cancel_after: u32,
    on_wait: &'a dyn Fn(),
}

impl RunHooks for Waiting<'_> {
    fn caught_up(&self, _: u64, _: u64) -> Result<(), String> {
        Ok(())
    }

    fn cancelled(&self) -> bool {
        self.waits.get() >= self.cancel_after
    }

    fn may_fence(&self) -> bool {
        if self.signal {
            return true;
        }
        if self.waits.get() == 0 {
            (self.on_wait)();
        }
        self.waits.set(self.waits.get().saturating_add(1));
        false
    }

    fn cutover(&self) -> Result<(), String> {
        Ok(())
    }
}

fn run(role: &WriterRole, pin: (Duration, u64), hooks: &Waiting<'_>) -> Result<Ran, String> {
    let src = info("src3");
    let kinds = kinds();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(role, &mut ids);
    let mut plan = plan(&src, None, &kinds, Duration::from_secs(30));
    plan.pin = pin;
    role.migrate_run(&plan, &mut sink, hooks)
}

/// A subset run of `src3` into `dst`, sweeping `dst` first when `sweep`.
fn subset_run(role: &WriterRole, sweep: bool, hooks: &Waiting<'_>) -> Result<Ran, String> {
    let src = info("src3");
    let dst = info("dst");
    let subset = tenant_a();
    let kinds = kinds();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(role, &mut ids);
    let mut plan = plan(&src, Some(&subset), &kinds, Duration::from_secs(30));
    plan.sweep = sweep.then_some(&dst);
    role.migrate_run(&plan, &mut sink, hooks)
}

fn cut_over() -> Waiting<'static> {
    Waiting {
        signal: true,
        waits: Cell::new(0),
        cancel_after: u32::MAX,
        on_wait: &|| {},
    }
}

#[test]
fn a_pin_past_its_time_fails_the_run_naming_the_setting() {
    let role = role();
    load(&role);
    let failed = run(&role, (Duration::ZERO, 1 << 20), &cut_over());
    let why = failed.expect_err("the pin lapsed");
    assert!(
        why.contains("serverless.migration.pin_millis") && why.contains("[src3][0]"),
        "{why}"
    );
    assert!(!role.migration_holds("src3-uuid"), "the pins are let go");
}

#[test]
fn a_pin_past_its_blob_bound_fails_the_run_naming_the_setting() {
    let role = role();
    load(&role);
    // The copy's own writes into the target land in this node's log.
    let failed = run(&role, (Duration::from_secs(600), 0), &cut_over());
    let why = failed.expect_err("the pin lapsed");
    assert!(
        why.contains("serverless.migration.max_pinned_blobs") && why.contains("(0)"),
        "{why}"
    );
}

#[test]
fn a_run_whose_shards_were_let_go_stops_at_its_next_tail_round() {
    let role = role();
    load(&role);
    let release = || {
        role.release_all();
    };
    let hooks = Waiting {
        signal: false,
        waits: Cell::new(0),
        cancel_after: 5,
        on_wait: &release,
    };
    let ran = run(&role, (Duration::from_secs(600), 1 << 20), &hooks);
    assert!(
        ran.as_ref()
            .is_err_and(|e| e.contains("[src3][0] was let go")),
        "a run waiting for its signal notices the shards went: {ran:?}"
    );
    assert_eq!(hooks.waits.get(), 1, "at the first round after the release");
}

#[test]
fn a_run_whose_lease_ran_out_stops_at_its_next_tail_round() {
    let role = role();
    let standing = Arc::new(AtomicBool::new(true));
    let read = Arc::clone(&standing);
    assert!(role.set_lease_standing(Arc::new(move || read.load(Ordering::Acquire))));
    load(&role);
    let lapse = || standing.store(false, Ordering::Release);
    let hooks = Waiting {
        signal: false,
        waits: Cell::new(0),
        cancel_after: 5,
        on_wait: &lapse,
    };
    let ran = run(&role, (Duration::from_secs(600), 1 << 20), &hooks);
    assert!(
        ran.as_ref()
            .is_err_and(|e| e.contains("[src3][0]: this node's lease ran out")),
        "the shards are kept open, but the lease is gone: {ran:?}"
    );
    assert_eq!(hooks.waits.get(), 1);
}

/// A first run stopped before its fence, then the source deletes three of
/// its subset's documents and moves one out of it, with no run reading.
fn stopped_then_changed(role: &WriterRole) {
    load(role);
    let stop = Waiting {
        signal: false,
        waits: Cell::new(0),
        cancel_after: 1,
        on_wait: &|| {},
    };
    assert_eq!(subset_run(role, false, &stop), Ok(Ran::Cancelled));
    assert_eq!(tenant(role, "dst", "d0").as_deref(), Some(A), "copied");
    let changes = [
        op_in("src3", OpKind::Delete, "d0", ""),
        op_in("src3", OpKind::Delete, "d2", ""),
        op_in("src3", OpKind::Delete, "d4", ""),
        op_in("src3", OpKind::Index, "d6", B),
    ];
    assert!(bulk(role, &changes).iter().all(|s| *s == 200));
}

#[test]
fn a_resumed_run_sweeps_what_the_source_no_longer_holds_from_the_target() {
    let role = role();
    stopped_then_changed(&role);
    let ran = subset_run(&role, true, &cut_over()).expect("runs");
    assert!(matches!(ran, Ran::CutOver { .. }), "{ran:?}");
    for n in 0..30 {
        let id = format!("d{n}");
        let want = (n % 2 == 0 && ![0, 2, 4, 6].contains(&n)).then_some(A);
        assert_eq!(tenant(&role, "dst", &id).as_deref(), want, "{id}");
    }
}

#[test]
fn without_the_sweep_the_target_keeps_what_the_source_deleted() {
    // The control: the copy alone leaves the deleted and the departed.
    let role = role();
    stopped_then_changed(&role);
    let ran = subset_run(&role, false, &cut_over()).expect("runs");
    assert!(matches!(ran, Ran::CutOver { .. }), "{ran:?}");
    assert_eq!(tenant(&role, "dst", "d0").as_deref(), Some(A));
    assert_eq!(tenant(&role, "dst", "d6").as_deref(), Some(A));
}
