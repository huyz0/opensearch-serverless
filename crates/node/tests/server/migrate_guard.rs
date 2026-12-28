//! docs/specs/index-migration AC-4 and AC-5 on one writer: a subset copy of
//! `src` into `dst` converges, cuts over under the fence, and the source's
//! guard then sends each write where the subset rule says.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_doc::mapping::json::parse;
use oss_format::{NodeLogEpoch, ShardKey};
use oss_node::writer::migrate::guard::Guard;
use oss_node::writer::migrate::shard::{Fenced, ShardJob};
use oss_node::writer::migrate::sink::RoleSink;
use oss_node::writer::migrate::subset::{Kind, Subset};
use oss_node::writer::{RoleTarget, Routes, WriterRole};
use oss_writer::bulk::{
    Action, Bulk, IdGenerator, IndexInfo, ItemResult, Kind as OpKind, Op, Owner, Planned,
    doc_status,
};
use oss_writer::index::Expect;
use oss_writer::log::{
    CommitterConfig, EpochLease, NodeLogCommitter, NodeLogStore, Refusal, ShardAdmission,
};
use oss_writer::mapping::Mapping;

struct Lease;

impl EpochLease for Lease {
    fn record(&self, _: &[NodeLogEpoch]) -> Result<(), Refusal> {
        Ok(())
    }
}

struct Admit;

impl ShardAdmission for Admit {
    fn admit(&self, _: &ShardKey, _: i64, _: u64) -> Result<(), Refusal> {
        Ok(())
    }
}

pub(super) const A: &str = r#"{"tenant":"a"}"#;
pub(super) const B: &str = r#"{"tenant":"b"}"#;

/// `src` and `dst` of one shard, `src3` of three.
pub(super) fn info(name: &str) -> IndexInfo {
    let shards = if name == "src3" { 3 } else { 1 };
    IndexInfo {
        name: name.into(),
        uuid: format!("{name}-uuid"),
        shards,
        layout: None,
        partition_size: 1,
        routing_shards: shards,
        routing_required: false,
        write_block: Default::default(),
        read_block: false,
        split_max_bytes: None,
        min_copies: None,
        spare: None,
        copy_gate: None,
        quorum_logged: false,
        caps: oss_format::EngineCaps::HYBRID,
        default_pipeline: None,
        final_pipeline: None,
        merge: Default::default(),
    }
}

/// `src`, `src3` and `dst`, every shard held here.
struct Local;

impl Routes for Local {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        matches!(name, "src" | "src3" | "dst").then(|| info(name))
    }

    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        Owner::Local
    }

    fn forward(&self, _: &str, _: &IndexInfo, _: u32, group: &[Planned<'_>]) -> Vec<ItemResult> {
        unreachable!("every shard is local: {}", group.len())
    }
}

pub(super) fn role() -> Arc<WriterRole> {
    role_on(Arc::new(Emulator::new(1 << 30, 7)))
}

/// [`role`] over `store`, so a test can read its meter.
pub(super) fn role_on(store: Arc<Emulator>) -> Arc<WriterRole> {
    let log = NodeLogStore::new(store as Arc<dyn BlobStore>, "", "node-1").expect("names");
    let committer = Arc::new(NodeLogCommitter::new(
        log,
        7,
        Box::new(Arc::new(Lease)),
        Box::new(Arc::new(Admit)),
        CommitterConfig {
            window: Duration::from_millis(0),
            ..CommitterConfig::default()
        },
    ));
    let role = Arc::new(WriterRole::new(committer, Arc::new(Local)));
    for (name, shard) in [
        ("src", 0),
        ("dst", 0),
        ("src3", 0),
        ("src3", 1),
        ("src3", 2),
    ] {
        role.open_shard(
            &info(name),
            shard,
            3,
            Mapping::parse(br#"{"properties":{"tenant":{"type":"keyword"}}}"#).expect("mapping"),
        )
        .expect("opens");
    }
    role
}

/// One operation on `src`: an `index` or `delete` of `id`.
pub(super) fn op(kind: OpKind, id: &str, source: &str) -> Op {
    op_in("src", kind, id, source)
}

/// [`op`] on `index`.
pub(super) fn op_in(index: &str, kind: OpKind, id: &str, source: &str) -> Op {
    Op {
        action: Action {
            kind,
            index: Some(index.into()),
            id: Some(id.into()),
            routing: None,
            create: false,
            expect: Expect::default(),
            pipeline: None,
            require_alias: false,
            migration: None,
        },
        source: source.as_bytes().to_vec(),
    }
}

/// `op` conditional on the source's sequence number 0, term 3.
fn conditional(mut op: Op) -> Op {
    op.action.expect.if_seq_no = 0;
    op.action.expect.if_primary_term = 3;
    op
}

/// Runs `ops` as a bulk on `role`: each item's document status.
pub(super) fn bulk(role: &WriterRole, ops: &[Op]) -> Vec<u16> {
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut target = RoleTarget::new(role);
    let mut run = Bulk::new(&mut target, &mut ids, 0, false);
    run.slice(ops).expect("slice");
    run.finish()
        .expect("finish")
        .iter()
        .map(doc_status)
        .collect()
}

pub(super) fn tenant(role: &WriterRole, index: &str, id: &str) -> Option<String> {
    let info = info(index);
    let doc = (0..info.shards).find_map(|shard| role.get(&info, shard, id, true).expect("get"))?;
    let json = String::from_utf8(doc.source).expect("utf-8");
    Some(json)
}

pub(super) fn tenant_a() -> Subset {
    Subset::parse(&parse(br#"{"term":{"tenant":"a"}}"#).expect("json")).expect("subset")
}

pub(super) fn keyword(field: &str) -> Option<Kind> {
    (field == "tenant").then_some(Kind::Keyword)
}

/// A copy of `src` shard 0 into `dst` by `subset`.
fn job<'a>(src: &'a IndexInfo, subset: Option<&'a Subset>) -> ShardJob<'a> {
    ShardJob {
        index: src,
        shard: 0,
        target: "dst",
        subset,
        kinds: &keyword,
        node: "node-1",
        bulk: (500, 4 << 20),
        pin: (Duration::from_secs(600), 1 << 20),
        converge: (0, 10),
    }
}

fn guard(subset: Option<Subset>) -> Arc<Guard> {
    Arc::new(Guard::new(
        "dst",
        subset,
        HashMap::from([("tenant".to_owned(), Kind::Keyword)]),
        Duration::from_secs(600),
    ))
}

#[test]
fn after_cutover_the_source_guard_sends_writes_where_the_subset_rule_says() {
    subset_guard_routes(1);
}

#[test]
fn the_guard_routes_alike_on_the_pipelined_write_path() {
    subset_guard_routes(4);
}

fn subset_guard_routes(depth: usize) {
    let role = role();
    role.set_pipeline_depth(depth);
    let statuses = bulk(
        &role,
        &[
            op(OpKind::Index, "a1", A),
            op(OpKind::Index, "a2", A),
            op(OpKind::Index, "b1", B),
        ],
    );
    assert!(statuses.iter().all(|s| *s == 201), "{statuses:?}");

    let subset = tenant_a();
    let src = info("src");
    let job = job(&src, Some(&subset));
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let mut converged = role.migrate_converge(&job, &mut sink).expect("converges");
    let guard = guard(Some(subset.clone()));
    // Written after the copy: the fence's last tail round carries them.
    let statuses = bulk(
        &role,
        &[op(OpKind::Index, "a5", A), op(OpKind::Index, "a6", B)],
    );
    assert_eq!(statuses, [201, 201]);
    // A write sent while the fence holds the shard waits for the cutover,
    // then goes where the guard sends it.
    let mut held = None;
    let fenced = role
        .migrate_fence(
            &job,
            &mut sink,
            &mut converged,
            after(Duration::from_secs(30)),
            &guard,
            &mut |_| {
                let writer = Arc::clone(&role);
                held = Some(std::thread::spawn(move || {
                    bulk(&writer, &[op(OpKind::Index, "a7", A)])
                }));
                std::thread::sleep(Duration::from_millis(200));
                assert!(tenant(&role, "src", "a7").is_none(), "held");
                Ok(())
            },
        )
        .expect("fences");
    assert!(matches!(fenced, Fenced::CutOver { .. }), "{fenced:?}");
    let held = held.expect("sent").join().expect("joins");
    assert_eq!(held, [201], "acknowledged once let go, not refused");
    assert_eq!(tenant(&role, "dst", "a7").as_deref(), Some(A));
    assert_eq!(tenant(&role, "src", "a7"), None);
    role.migrate_unpin(&converged);
    assert!(tenant(&role, "dst", "a1").is_some() && tenant(&role, "dst", "b1").is_none());
    assert_eq!(tenant(&role, "dst", "a5").as_deref(), Some(A));
    assert_eq!(tenant(&role, "dst", "a6"), None, "out of the subset");

    let statuses = bulk(
        &role,
        &[
            // In the subset: the target takes it, the source never sees it.
            op(OpKind::Index, "a3", A),
            // Out of it: the source's.
            op(OpKind::Index, "b2", B),
            // Leaves the subset: the source takes it, the target drops it.
            op(OpKind::Index, "a1", B),
            // A delete reaches the target's copy.
            op(OpKind::Delete, "a2", ""),
            // Conditional on the source's sequence numbers, as a resolved
            // update is: refused, retryable.
            conditional(op(OpKind::Index, "a4", A)),
            conditional(op(OpKind::Delete, "b2", "")),
            // Rewritten into the subset: the target's from now, gone from the
            // source.
            op(OpKind::Index, "b1", A),
        ],
    );
    assert_eq!(statuses, [201, 201, 200, 200, 429, 429, 201]);
    assert_eq!(tenant(&role, "dst", "b1").as_deref(), Some(A));
    assert_eq!(tenant(&role, "src", "b1"), None);
    // An id written twice in one group: the first write as routed, the
    // second refused, retryable, as the two cannot be ordered across indices.
    let statuses = bulk(
        &role,
        &[op(OpKind::Index, "c1", B), op(OpKind::Index, "c1", A)],
    );
    assert_eq!(statuses, [201, 429]);
    assert_eq!(tenant(&role, "src", "c1").as_deref(), Some(B));
    assert_eq!(tenant(&role, "dst", "c1"), None);
    assert_eq!(
        tenant(&role, "dst", "a3").as_deref(),
        Some(r#"{"tenant":"a"}"#)
    );
    assert_eq!(tenant(&role, "src", "a3"), None);
    assert_eq!(
        tenant(&role, "src", "b2").as_deref(),
        Some(r#"{"tenant":"b"}"#)
    );
    assert_eq!(tenant(&role, "dst", "b2"), None);
    assert_eq!(
        tenant(&role, "src", "a1").as_deref(),
        Some(r#"{"tenant":"b"}"#)
    );
    assert_eq!(tenant(&role, "dst", "a1"), None);
    assert_eq!(tenant(&role, "dst", "a2"), None);
    assert_eq!(tenant(&role, "dst", "a4"), None);
    assert_eq!(tenant(&role, "src", "a4"), None);
}

#[test]
fn a_whole_index_guard_sends_every_write_to_the_target() {
    let role = role();
    assert_eq!(bulk(&role, &[op(OpKind::Index, "b1", B)]), [201]);
    let src = info("src");
    let job = job(&src, None);
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let mut converged = role.migrate_converge(&job, &mut sink).expect("converges");
    let fenced = role
        .migrate_fence(
            &job,
            &mut sink,
            &mut converged,
            after(Duration::from_secs(30)),
            &guard(None),
            &mut |_| Ok(()),
        )
        .expect("fences");
    assert!(matches!(fenced, Fenced::CutOver { .. }), "{fenced:?}");
    role.migrate_unpin(&converged);
    let statuses = bulk(
        &role,
        &[op(OpKind::Index, "b2", B), op(OpKind::Delete, "b1", "")],
    );
    assert_eq!(statuses, [201, 200]);
    assert_eq!(tenant(&role, "dst", "b2").as_deref(), Some(B));
    assert_eq!(tenant(&role, "src", "b2"), None);
    assert_eq!(tenant(&role, "dst", "b1"), None);
    assert_eq!(
        tenant(&role, "src", "b1").as_deref(),
        Some(B),
        "the source is left as it was"
    );
}

#[test]
fn a_fence_past_its_hold_cuts_nothing_over() {
    let role = role();
    let src = info("src");
    let subset = tenant_a();
    let job = job(&src, Some(&subset));
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let mut converged = role.migrate_converge(&job, &mut sink).expect("converges");
    let mut cut = false;
    let fenced = role
        .migrate_fence(
            &job,
            &mut sink,
            &mut converged,
            after(Duration::ZERO),
            &guard(Some(subset.clone())),
            &mut |_| {
                cut = true;
                Ok(())
            },
        )
        .expect("fences");
    assert_eq!(fenced, Fenced::TooLong);
    assert!(!cut, "no cutover past the hold");
    role.migrate_unpin(&converged);
    assert_eq!(bulk(&role, &[op(OpKind::Index, "a1", A)]), [201]);
    assert_eq!(
        tenant(&role, "src", "a1").as_deref(),
        Some(A),
        "no guard set"
    );
    assert_eq!(tenant(&role, "dst", "a1"), None);
}

#[test]
fn a_fence_refuses_once_the_lease_lapsed() {
    let role = role();
    let standing = Arc::new(AtomicBool::new(true));
    let read = Arc::clone(&standing);
    assert!(role.set_lease_standing(Arc::new(move || read.load(Ordering::Relaxed))));
    let src = info("src");
    let subset = tenant_a();
    let job = job(&src, Some(&subset));
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let mut converged = role.migrate_converge(&job, &mut sink).expect("converges");
    standing.store(false, Ordering::Relaxed);
    let mut cut = false;
    let refused = role.migrate_fence(
        &job,
        &mut sink,
        &mut converged,
        after(Duration::from_secs(30)),
        &guard(Some(subset.clone())),
        &mut |_| {
            cut = true;
            Ok(())
        },
    );
    assert!(
        refused.as_ref().is_err_and(|e| e.contains("lease")),
        "{refused:?}"
    );
    assert!(!cut);
    role.migrate_unpin(&converged);
    standing.store(true, Ordering::Relaxed);
    assert!(
        role.migrate_converge(&job, &mut sink).is_ok(),
        "the pin was let go"
    );
}

#[test]
fn a_migrating_index_stays_held_until_the_migration_lets_go() {
    let role = role();
    let src = info("src");
    assert!(!role.migration_holds(&src.uuid));
    let job = job(&src, None);
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let converged = role.migrate_converge(&job, &mut sink).expect("converges");
    assert!(
        role.migration_holds(&src.uuid),
        "kept from sleep, eviction and hand-back"
    );
    assert!(!role.migration_holds("dst-uuid"));
    role.migrate_unpin(&converged);
    drop(converged);
    assert!(!role.migration_holds(&src.uuid));
}

/// The instant `d` from now.
fn after(d: Duration) -> std::time::Instant {
    std::time::Instant::now().checked_add(d).expect("in range")
}
