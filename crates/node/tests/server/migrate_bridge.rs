//! docs/specs/index-migration AC-7: a run advances its pins at every tail
//! round, so a run waiting for its signal longer than its pin's time, or
//! while the node writes more than its pin's blob bound, still cuts over
//! with every write; the copy is the first gap, and one longer than the
//! time still fails naming the setting.

use std::cell::Cell;
use std::collections::HashMap;
use std::time::Duration;

use oss_node::writer::WriterRole;
use oss_node::writer::migrate::run::{Ran, RunHooks};
use oss_node::writer::migrate::sink::RoleSink;
use oss_writer::bulk::{IdGenerator, Kind as OpKind};

use super::migrate_guard::{A, B, bulk, info, op_in, role, tenant};
use super::migrate_run::{kinds, load, plan};

/// Hooks that hold the run for `polls` polls of its signal, writing to the
/// source at each, then let it cut over.
struct Polled<'a> {
    polls: u32,
    seen: Cell<u32>,
    each: &'a dyn Fn(u32),
}

impl RunHooks for Polled<'_> {
    fn caught_up(&self, _: u64, _: u64) -> Result<(), String> {
        Ok(())
    }

    fn cancelled(&self) -> bool {
        false
    }

    fn may_fence(&self) -> bool {
        let n = self.seen.get();
        if n >= self.polls {
            return true;
        }
        (self.each)(n);
        self.seen.set(n.saturating_add(1));
        false
    }

    fn cutover(&self) -> Result<(), String> {
        Ok(())
    }
}

/// A whole run of `src3` into `dst` under `pin`, held for `polls` polls
/// with one write (an index, or every third a delete) at each, then
/// checked: the target holds exactly the source's live documents.
fn held_run(role: &WriterRole, pin: (Duration, u64), polls: u32) -> Result<Ran, String> {
    load(role);
    let ledger = std::cell::RefCell::new(
        (0..30)
            .map(|n| (format!("d{n}"), Some(if n % 2 == 0 { A } else { B })))
            .collect::<HashMap<_, _>>(),
    );
    let each = |n: u32| {
        let id = format!("d{}", n % 30);
        let delete = n % 3 == 2;
        let (kind, body) = if delete {
            (OpKind::Delete, "")
        } else {
            (OpKind::Index, if n.is_multiple_of(2) { B } else { A })
        };
        let status = bulk(role, &[op_in("src3", kind, &id, body)])[0];
        assert!(matches!(status, 200 | 201 | 404), "write {n}: {status}");
        ledger.borrow_mut().insert(id, (!delete).then_some(body));
    };
    let hooks = Polled {
        polls,
        seen: Cell::new(0),
        each: &each,
    };
    let src = info("src3");
    let kinds = kinds();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(role, &mut ids);
    let mut plan = plan(&src, None, &kinds, Duration::from_secs(30));
    plan.pin = pin;
    let ran = role.migrate_run(&plan, &mut sink, &hooks)?;
    for (id, last) in ledger.borrow().iter() {
        assert_eq!(tenant(role, "dst", id).as_deref(), *last, "{id}");
    }
    Ok(ran)
}

#[test]
fn a_run_waiting_past_its_pin_time_cuts_over_with_every_write() {
    let role = role();
    // Sixty polls of 50 ms each: a three-second wait under a 1.5 s pin.
    let ran = held_run(&role, (Duration::from_millis(1_500), 1 << 20), 60);
    assert!(matches!(ran, Ok(Ran::CutOver { .. })), "{ran:?}");
}

#[test]
fn a_run_waiting_while_the_log_passes_its_blob_bound_cuts_over_with_every_write() {
    let role = role();
    // One write a poll, and the round's target writes: well past 16 blobs
    // in all, a few between two rounds.
    let ran = held_run(&role, (Duration::from_secs(600), 16), 40);
    assert!(matches!(ran, Ok(Ran::CutOver { .. })), "{ran:?}");
}

#[test]
fn a_copy_longer_than_the_pin_time_still_fails_naming_the_setting() {
    let role = role();
    load(&role);
    let src = info("src3");
    let kinds = kinds();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let mut plan = plan(&src, None, &kinds, Duration::from_secs(30));
    // The copy, the first gap, takes longer than no time at all.
    plan.pin = (Duration::ZERO, 1 << 20);
    let hooks = Polled {
        polls: 0,
        seen: Cell::new(0),
        each: &|_| {},
    };
    let why = role
        .migrate_run(&plan, &mut sink, &hooks)
        .expect_err("the pin lapsed in the copy");
    assert!(
        why.contains("serverless.migration.pin_millis") && why.contains("the copy being the first"),
        "{why}"
    );
}
