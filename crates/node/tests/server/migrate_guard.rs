//! docs/specs/index-migration AC-4 and AC-5 on one writer: a subset copy of
//! `src` into `dst` converges, cuts over under the fence, and the source's
//! guard then sends each write where the subset rule says.

use std::collections::HashMap;
use std::sync::Arc;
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

const A: &str = r#"{"tenant":"a"}"#;
const B: &str = r#"{"tenant":"b"}"#;

fn info(name: &str) -> IndexInfo {
    IndexInfo {
        name: name.into(),
        uuid: format!("{name}-uuid"),
        shards: 1,
        layout: None,
        partition_size: 1,
        routing_shards: 1,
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

/// `src` and `dst`, one shard each, both held here.
struct Local;

impl Routes for Local {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        matches!(name, "src" | "dst").then(|| info(name))
    }

    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        Owner::Local
    }

    fn forward(&self, _: &str, _: &IndexInfo, _: u32, group: &[Planned<'_>]) -> Vec<ItemResult> {
        unreachable!("every shard is local: {}", group.len())
    }
}

fn role() -> Arc<WriterRole> {
    let store = Arc::new(Emulator::new(1 << 30, 7));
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
    for name in ["src", "dst"] {
        role.open_shard(
            &info(name),
            0,
            3,
            Mapping::parse(br#"{"properties":{"tenant":{"type":"keyword"}}}"#).expect("mapping"),
        )
        .expect("opens");
    }
    role
}

/// One operation on `src`: an `index`, `update` or `delete` of `id`.
fn op(kind: OpKind, id: &str, source: &str) -> Op {
    Op {
        action: Action {
            kind,
            index: Some("src".into()),
            id: Some(id.into()),
            routing: None,
            create: false,
            expect: Expect::default(),
            pipeline: None,
            require_alias: false,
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
fn bulk(role: &WriterRole, ops: &[Op]) -> Vec<u16> {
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

fn tenant(role: &WriterRole, index: &str, id: &str) -> Option<String> {
    let doc = role.get(&info(index), 0, id, true).expect("get")?;
    let json = String::from_utf8(doc.source).expect("utf-8");
    Some(json)
}

#[test]
fn after_cutover_the_source_guard_sends_writes_where_the_subset_rule_says() {
    let role = role();
    let statuses = bulk(
        &role,
        &[
            op(OpKind::Index, "a1", A),
            op(OpKind::Index, "a2", A),
            op(OpKind::Index, "b1", B),
        ],
    );
    assert!(statuses.iter().all(|s| *s == 201), "{statuses:?}");

    let subset =
        Subset::parse(&parse(br#"{"term":{"tenant":"a"}}"#).expect("json")).expect("subset");
    let kinds = |f: &str| (f == "tenant").then_some(Kind::Keyword);
    let src = info("src");
    let job = ShardJob {
        index: &src,
        shard: 0,
        target: "dst",
        subset: Some(&subset),
        kinds: &kinds,
        node: "node-1",
        bulk: (500, 4 << 20),
        pin: (Duration::from_secs(600), 1 << 20),
        converge: (0, 10),
    };
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let mut converged = role.migrate_converge(&job, &mut sink).expect("converges");
    let guard = Arc::new(Guard::new(
        "dst",
        Some(subset.clone()),
        HashMap::from([("tenant".to_owned(), Kind::Keyword)]),
        Duration::from_secs(600),
    ));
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
            Duration::from_secs(30),
            &guard,
            &mut || {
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
