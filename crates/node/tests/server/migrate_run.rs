//! docs/specs/index-migration on one writer: a whole run of a quiet
//! three-shard source, every shard fenced around one cutover, a refused
//! cutover, a cancel while waiting for a signal and while every shard is
//! held, a fence past its hold, and the count checked before the cutover.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Duration;

use oss_node::writer::WriterRole;
use oss_node::writer::migrate::count::{Check, MatchCounter};
use oss_node::writer::migrate::run::{Ran, RunHooks, RunPlan};
use oss_node::writer::migrate::sink::RoleSink;
use oss_node::writer::migrate::subset::{Kind, Subset};
use oss_writer::bulk::{IdGenerator, Kind as OpKind};

use super::migrate_guard::{A, B, bulk, info, op_in, role, tenant, tenant_a};

/// Hooks that cut over by calling `on_cutover`, and count.
struct Hooks<'a> {
    cutovers: Cell<u32>,
    caught_up: RefCell<Option<(u64, u64)>>,
    cancel: Cell<bool>,
    /// The call of `cancelled` from which it answers true, counted from 1.
    cancel_from: Cell<u32>,
    asked: Cell<u32>,
    cancel_when_caught_up: Cell<bool>,
    signal: Cell<bool>,
    /// Copies let start, and copies ended.
    copies: Cell<(u32, u32)>,
    on_cutover: &'a dyn Fn() -> Result<(), String>,
}

impl<'a> Hooks<'a> {
    fn new(on_cutover: &'a dyn Fn() -> Result<(), String>) -> Self {
        Self {
            cutovers: Cell::new(0),
            caught_up: RefCell::new(None),
            cancel: Cell::new(false),
            cancel_from: Cell::new(u32::MAX),
            asked: Cell::new(0),
            cancel_when_caught_up: Cell::new(false),
            signal: Cell::new(true),
            copies: Cell::new((0, 0)),
            on_cutover,
        }
    }
}

impl RunHooks for Hooks<'_> {
    fn caught_up(&self, copied: u64, tail: u64) -> Result<(), String> {
        *self.caught_up.borrow_mut() = Some((copied, tail));
        if self.cancel_when_caught_up.get() {
            self.cancel.set(true);
        }
        Ok(())
    }

    fn cancelled(&self) -> bool {
        self.asked.set(self.asked.get().saturating_add(1));
        self.cancel.get() || self.asked.get() >= self.cancel_from.get()
    }

    fn may_copy(&self) -> bool {
        let (started, ended) = self.copies.get();
        assert_eq!(started, ended, "one shard copied at a time");
        self.copies.set((started.saturating_add(1), ended));
        true
    }

    fn copied(&self) {
        let (started, ended) = self.copies.get();
        self.copies.set((started, ended.saturating_add(1)));
    }

    fn may_fence(&self) -> bool {
        self.signal.get()
    }

    fn cutover(&self) -> Result<(), String> {
        self.cutovers.set(self.cutovers.get().saturating_add(1));
        (self.on_cutover)()
    }
}

fn kinds() -> HashMap<String, Kind> {
    HashMap::from([("tenant".to_owned(), Kind::Keyword)])
}

fn plan<'a>(
    source: &'a oss_writer::bulk::IndexInfo,
    subset: Option<&'a Subset>,
    kinds: &'a HashMap<String, Kind>,
    hold: Duration,
) -> RunPlan<'a> {
    RunPlan {
        source,
        target: "dst",
        subset,
        kinds,
        node: "node-1",
        bulk: (2, 4 << 20),
        pin: (Duration::from_secs(600), 1 << 20),
        converge: (0, 10),
        hold,
        guard: Duration::from_secs(600),
        fence_tries: 2,
        check: None,
    }
}

/// Writes 30 documents, tenant a on even numbers, over `src3`'s shards.
fn load(role: &WriterRole) {
    let ops: Vec<_> = (0..30)
        .map(|n| {
            op_in(
                "src3",
                OpKind::Index,
                &format!("d{n}"),
                if n % 2 == 0 { A } else { B },
            )
        })
        .collect();
    assert!(bulk(role, &ops).iter().all(|s| *s == 201));
}

#[test]
fn a_subset_run_fences_every_shard_around_one_cutover() {
    let role = role();
    load(&role);
    let src = info("src3");
    let subset = tenant_a();
    let kinds = kinds();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    let ran = role
        .migrate_run(
            &plan(&src, Some(&subset), &kinds, Duration::from_secs(30)),
            &mut sink,
            &hooks,
        )
        .expect("runs");
    assert_eq!(hooks.cutovers.get(), 1, "one cutover for the three shards");
    assert_eq!(hooks.copies.get(), (3, 3), "each copy let start and ended");
    assert!(matches!(ran, Ran::CutOver { copied: 30, .. }), "{ran:?}");
    assert_eq!(*hooks.caught_up.borrow(), Some((30, 0)));
    for n in 0..30 {
        let id = format!("d{n}");
        let want = (n % 2 == 0).then_some(A);
        assert_eq!(tenant(&role, "dst", &id).as_deref(), want, "{id}");
    }
    // Guarded: a subset write through the source lands in the target.
    assert_eq!(bulk(&role, &[op_in("src3", OpKind::Index, "e1", A)]), [201]);
    assert_eq!(tenant(&role, "dst", "e1").as_deref(), Some(A));
    assert_eq!(tenant(&role, "src3", "e1"), None);
    assert!(role.migration_holds("src3-uuid"), "guarded for its window");
}

#[test]
fn a_refused_cutover_fails_the_run_and_leaves_the_source_unguarded() {
    let role = role();
    load(&role);
    let src = info("src3");
    let kinds = kinds();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let refuse = || Err("the alias change was refused".to_owned());
    let hooks = Hooks::new(&refuse);
    let failed = role.migrate_run(
        &plan(&src, None, &kinds, Duration::from_secs(30)),
        &mut sink,
        &hooks,
    );
    assert_eq!(failed, Err("the alias change was refused".to_owned()));
    assert_eq!(bulk(&role, &[op_in("src3", OpKind::Index, "e1", A)]), [201]);
    assert_eq!(tenant(&role, "src3", "e1").as_deref(), Some(A), "no guard");
    assert!(
        !role.migration_holds("src3-uuid"),
        "the pins and holds are let go"
    );
}

#[test]
fn a_run_cancelled_before_its_fence_cuts_nothing_over() {
    let role = role();
    load(&role);
    let src = info("src3");
    let kinds = kinds();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    // Waits for a signal that never comes, until cancelled once caught up.
    hooks.signal.set(false);
    hooks.cancel_when_caught_up.set(true);
    let ran = role
        .migrate_run(
            &plan(&src, None, &kinds, Duration::from_secs(30)),
            &mut sink,
            &hooks,
        )
        .expect("runs");
    assert_eq!(ran, Ran::Cancelled);
    assert!(
        hooks.caught_up.borrow().is_some(),
        "cancelled while waiting"
    );
    assert_eq!(hooks.cutovers.get(), 0);
    assert!(!role.migration_holds("src3-uuid"));
}

#[test]
fn a_fence_too_long_on_every_try_fails_the_run() {
    let role = role();
    load(&role);
    let src = info("src3");
    let kinds = kinds();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    let failed = role.migrate_run(&plan(&src, None, &kinds, Duration::ZERO), &mut sink, &hooks);
    assert!(
        failed.as_ref().is_err_and(|e| e.contains("2 tries")),
        "{failed:?}"
    );
    assert_eq!(hooks.cutovers.get(), 0);
    assert_eq!(
        tenant(&role, "src3", "d0").as_deref(),
        Some(A),
        "the source is untouched"
    );
}

#[test]
fn a_cancel_while_every_shard_is_held_cuts_nothing_over() {
    let role = role();
    load(&role);
    let src = info("src3");
    let kinds = kinds();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    // Asked before each of the three converges, before the fence, then by
    // the innermost fence: the fifth call is inside every hold.
    hooks.cancel_from.set(5);
    let ran = role
        .migrate_run(
            &plan(&src, None, &kinds, Duration::from_secs(30)),
            &mut sink,
            &hooks,
        )
        .expect("runs");
    assert_eq!(ran, Ran::Cancelled);
    assert_eq!(hooks.asked.get(), 5, "cancelled at the innermost fence");
    assert_eq!(hooks.cutovers.get(), 0);
    assert!(!role.migration_holds("src3-uuid"), "no guard");
    assert_eq!(bulk(&role, &[op_in("src3", OpKind::Index, "e1", A)]), [201]);
    assert_eq!(tenant(&role, "src3", "e1").as_deref(), Some(A));
}

/// One write at a time to `src3`, retried while refused 429, until `stop`;
/// the ledger holds each id's last acknowledged source, none once deleted.
fn writes(
    role: &WriterRole,
    stop: &std::sync::atomic::AtomicBool,
    ledger: &std::sync::Mutex<HashMap<String, Option<String>>>,
) -> u64 {
    use std::sync::atomic::Ordering;
    let mut n = 0u64;
    while !stop.load(Ordering::Acquire) {
        n = n.saturating_add(1);
        let id = format!("d{}", n % 200);
        // Each write is acknowledged before the next: a few milliseconds
        // apart, so the run's copy and tail rounds see them arrive.
        std::thread::sleep(Duration::from_micros(300));
        let delete = n.is_multiple_of(7);
        let tenant = if (n / 3).is_multiple_of(2) { "a" } else { "b" };
        let source = format!("{{\"tenant\":\"{tenant}\",\"n\":{n}}}");
        let (kind, body) = if delete {
            (OpKind::Delete, "")
        } else {
            (OpKind::Index, source.as_str())
        };
        loop {
            let status = bulk(role, &[op_in("src3", kind, &id, body)])[0];
            match status {
                200 | 201 => {
                    let value = (!delete).then(|| source.clone());
                    ledger.lock().expect("ledger").insert(id.clone(), value);
                    break;
                }
                404 if delete => {
                    ledger.lock().expect("ledger").insert(id.clone(), None);
                    break;
                }
                429 => std::thread::sleep(Duration::from_millis(2)),
                other => panic!("write {n} of {id}: {other}"),
            }
        }
    }
    n
}

#[test]
fn a_subset_run_under_writes_leaves_the_target_holding_exactly_the_matching_documents() {
    let role = role();
    load(&role);
    let src = info("src3");
    let subset = tenant_a();
    let kinds = kinds();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let ledger = std::sync::Mutex::new(HashMap::new());
    for n in 0..30 {
        let source = if n % 2 == 0 { A } else { B };
        ledger
            .lock()
            .expect("ledger")
            .insert(format!("d{n}"), Some(source.to_owned()));
    }
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    let written = std::thread::scope(|scope| {
        let writer = scope.spawn(|| writes(&role, &stop, &ledger));
        // The run starts with writes already flowing, so its copies, tails
        // and fence all meet them.
        while ledger.lock().expect("ledger").len() < 40 {
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut ids = IdGenerator::new(0, [0; 6]);
        let mut sink = RoleSink::new(&role, &mut ids);
        let ran = role.migrate_run(
            &plan(&src, Some(&subset), &kinds, Duration::from_secs(30)),
            &mut sink,
            &hooks,
        );
        // Stopped at once: a write after the cutover would overwrite an
        // earlier one the run lost, and hide it.
        stop.store(true, std::sync::atomic::Ordering::Release);
        let written = writer.join().expect("writer");
        assert!(matches!(ran, Ok(Ran::CutOver { .. })), "{ran:?}");
        written
    });
    assert!(written >= 40, "{written}");
    assert_eq!(hooks.cutovers.get(), 1);
    let ledger = ledger.into_inner().expect("ledger");
    for (id, last) in &ledger {
        let want = last.as_deref().filter(|s| s.contains("\"tenant\":\"a\""));
        assert_eq!(tenant(&role, "dst", id).as_deref(), want, "{id}");
    }
}

/// The count of the documents of tenant a, over the sources' mapping.
fn tenant_a_count() -> oss_reader::subset_count::MatchCount {
    let mapping =
        oss_reader::mapping::Mapping::from_json(r#"{"properties":{"tenant":{"type":"keyword"}}}"#)
            .expect("mapping");
    oss_reader::subset_count::MatchCount::new(r#"{"term":{"tenant":"a"}}"#, mapping).expect("query")
}

#[test]
fn a_checked_subset_run_counts_both_sides_equal_and_cuts_over() {
    let role = role();
    load(&role);
    let src = info("src3");
    let dst = info("dst");
    let subset = tenant_a();
    let kinds = kinds();
    let count = tenant_a_count();
    let counter = |r: &oss_writer::index::DirectoryReader| count.count(r);
    let mut plan = plan(&src, Some(&subset), &kinds, Duration::from_secs(30));
    plan.check = Some(Check {
        target: &dst,
        matching: Some(&counter as &MatchCounter<'_>),
    });
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    let ran = role.migrate_run(&plan, &mut sink, &hooks).expect("runs");
    assert!(matches!(ran, Ran::CutOver { copied: 30, .. }), "{ran:?}");
    assert_eq!(hooks.cutovers.get(), 1);
    assert_eq!(
        role.migrate_count_target(&dst, std::time::Instant::now()),
        Ok(15)
    );
}

#[test]
fn a_target_holding_more_than_the_source_moved_fails_the_check_and_cuts_nothing_over() {
    let role = role();
    load(&role);
    // A document the source never held, written to the target directly.
    assert_eq!(
        bulk(&role, &[op_in("dst", OpKind::Index, "stray", A)]),
        [201]
    );
    let src = info("src3");
    let dst = info("dst");
    let subset = tenant_a();
    let kinds = kinds();
    let count = tenant_a_count();
    let counter = |r: &oss_writer::index::DirectoryReader| count.count(r);
    let mut plan = plan(&src, Some(&subset), &kinds, Duration::from_secs(30));
    plan.check = Some(Check {
        target: &dst,
        matching: Some(&counter as &MatchCounter<'_>),
    });
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    let err = role
        .migrate_run(&plan, &mut sink, &hooks)
        .expect_err("refused");
    assert!(
        err.contains("holds 16 documents") && err.contains("15"),
        "{err}"
    );
    assert_eq!(hooks.cutovers.get(), 0, "nothing cut over");
    assert!(
        !role.migration_holds("src3-uuid"),
        "the source is not guarded"
    );
}

#[test]
fn a_checked_whole_run_counts_every_live_document() {
    let role = role();
    load(&role);
    // A deleted source document is not moved, and not counted.
    assert_eq!(
        bulk(&role, &[op_in("src3", OpKind::Delete, "d1", B)]),
        [200]
    );
    let src = info("src3");
    let dst = info("dst");
    let kinds = HashMap::new();
    let mut plan = plan(&src, None, &kinds, Duration::from_secs(30));
    plan.check = Some(Check {
        target: &dst,
        matching: None,
    });
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    let ran = role.migrate_run(&plan, &mut sink, &hooks).expect("runs");
    assert!(matches!(ran, Ran::CutOver { .. }), "{ran:?}");
    assert_eq!(
        role.migrate_count_target(&dst, std::time::Instant::now()),
        Ok(29)
    );
}
