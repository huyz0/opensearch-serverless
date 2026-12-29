//! docs/specs/index-migration AC-10: what a quiet whole copy of a
//! one-shard, 200-document source costs in store requests, counted by the
//! emulator's meter, and that it lists nothing.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, Emulator, PriceClass, S3Op};
use oss_node::writer::migrate::run::{Ran, RunPlan};
use oss_node::writer::migrate::sink::RoleSink;
use oss_writer::bulk::{IdGenerator, Kind as OpKind};

use super::migrate_guard::{A, B, bulk, info, op_in, role_on, tenant};
use super::migrate_run::{Hooks, kinds, plan};

#[test]
fn a_quiet_copy_costs_its_budget_and_lists_nothing() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let role = role_on(Arc::clone(&store));
    let ops: Vec<_> = (0..200)
        .map(|n| {
            let tenant = if n % 2 == 0 { A } else { B };
            op_in("src", OpKind::Index, &format!("d{n}"), tenant)
        })
        .collect();
    assert!(bulk(&role, &ops).iter().all(|s| *s == 201));
    let meter = store.meter();
    let before = (
        meter.class_total(PriceClass::GetClass),
        meter.count(S3Op::Put) + meter.count(S3Op::Copy),
        meter.count(S3Op::List),
    );
    let src = info("src");
    let kinds = kinds();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    let ran = role
        .migrate_run(
            &RunPlan {
                // The settings' defaults: one bulk holds the whole copy.
                bulk: (500, 4 << 20),
                ..plan(&src, None, &kinds, Duration::from_secs(30))
            },
            &mut sink,
            &hooks,
        )
        .expect("runs");
    assert!(matches!(ran, Ran::CutOver { copied: 200, .. }), "{ran:?}");
    assert_eq!(tenant(&role, "dst", "d199").as_deref(), Some(B));
    let detail = "a whole copy of a quiet one-shard source of 200 documents";
    oss_testkit::budget::check(
        "migration.copy.gets",
        meter.class_total(PriceClass::GetClass) - before.0,
        detail,
    );
    oss_testkit::budget::check(
        "migration.copy.puts",
        meter.count(S3Op::Put) + meter.count(S3Op::Copy) - before.1,
        detail,
    );
    oss_testkit::budget::check(
        "migration.copy.lists",
        meter.count(S3Op::List) - before.2,
        detail,
    );
}

/// docs/specs/index-migration AC-12: what the registry adds to a run's
/// start, resume and end, on a bucket with room in its first page.
#[test]
fn a_runs_registry_entry_costs_one_read_and_one_write_at_each_step() {
    use oss_node::writer::migrate::bucket::{self, Entry, Kind, State};
    let store = Emulator::new(1 << 24, 7);
    let meter = store.meter();
    let counts = || {
        (
            meter.class_total(PriceClass::GetClass),
            meter
                .count(S3Op::Put)
                .saturating_add(meter.count(S3Op::Copy)),
            meter.count(S3Op::List),
        )
    };
    let entry = Entry {
        id: "m".to_owned(),
        kind: Kind::Migration,
        source: "src".to_owned(),
        target: "dst".to_owned(),
        state: State::Active,
        started_millis: 1,
        runner: None,
    };
    // Another run already in the bucket.
    let other = Entry {
        id: "other".to_owned(),
        ..entry.clone()
    };
    bucket::put(&store, &bucket::migrations(""), 1, &other).expect("puts");
    let spent = |before: (u64, u64, u64)| {
        let now = counts();
        (
            now.0.saturating_sub(before.0),
            now.1.saturating_sub(before.1),
            now.2.saturating_sub(before.2),
        )
    };
    let before = counts();
    bucket::put(&store, &bucket::migrations(""), 1, &entry).expect("puts");
    let start = spent(before);
    let detail = "a run's registry entry on a bucket with room in its first page";
    oss_testkit::budget::check("migration.registry.start.gets", start.0, detail);
    oss_testkit::budget::check("migration.registry.start.puts", start.1, detail);
    let before = counts();
    bucket::mark_final(&store, &bucket::migrations(""), 1, "m", 1).expect("marks");
    let end = spent(before);
    oss_testkit::budget::check("migration.registry.end.gets", end.0, detail);
    oss_testkit::budget::check("migration.registry.end.puts", end.1, detail);
    let before = counts();
    let resumed = Entry {
        started_millis: 2,
        ..entry
    };
    bucket::put(&store, &bucket::migrations(""), 1, &resumed).expect("puts");
    let resume = spent(before);
    oss_testkit::budget::check("migration.registry.resume.gets", resume.0, detail);
    oss_testkit::budget::check("migration.registry.resume.puts", resume.1, detail);
    oss_testkit::budget::check(
        "migration.registry.lists",
        start.2 + end.2 + resume.2,
        detail,
    );
}

/// docs/specs/index-migration AC-13: what a takeover pass reads before it
/// judges any run. A cluster that never registered a run reads its bucket
/// count once and nothing more; an owned bucket of one page is one read,
/// and a bucket never written is one read too. Nothing is written or listed.
#[test]
fn a_takeover_pass_reads_the_count_and_one_page_an_owned_bucket() {
    use oss_node::writer::migrate::bucket::{self, Entry, Kind, State};
    let store = Emulator::new(1 << 24, 7);
    let meter = store.meter();
    let counts = || {
        (
            meter.class_total(PriceClass::GetClass),
            meter
                .count(S3Op::Put)
                .saturating_add(meter.count(S3Op::Copy)),
            meter.count(S3Op::List),
        )
    };
    let before = counts();
    assert_eq!(
        bucket::count_if_set(&store, &bucket::migrations("")).expect("reads"),
        None
    );
    let unused = counts();
    let detail = "a takeover pass on a cluster that never registered a run";
    oss_testkit::budget::check("migration.adopt.unused.gets", unused.0 - before.0, detail);

    let count = bucket::count(&store, &bucket::migrations("")).expect("count");
    let entry = Entry {
        id: "m".to_owned(),
        kind: Kind::Migration,
        source: "src".to_owned(),
        target: "dst".to_owned(),
        state: State::Active,
        started_millis: 1,
        runner: Some(("n1".to_owned(), "gone".to_owned())),
    };
    bucket::put(&store, &bucket::migrations(""), count, &entry).expect("puts");
    let b = bucket::bucket_of("m", count);
    let before = counts();
    let active = bucket::scan(&store, &bucket::migrations(""), b).expect("scans");
    assert_eq!(active, [entry]);
    let written = counts();
    let empty = bucket::scan(&store, &bucket::migrations(""), (b + 1) % count).expect("scans");
    assert!(empty.is_empty());
    let after = counts();
    let detail = "a takeover pass reading an owned bucket of one page, and one never written";
    for gets in [written.0 - before.0, after.0 - written.0] {
        oss_testkit::budget::check("migration.adopt.bucket.gets", gets, detail);
    }
    oss_testkit::budget::check("migration.adopt.puts", after.1 - before.1, detail);
    oss_testkit::budget::check("migration.adopt.lists", after.2 - before.2, detail);
}
