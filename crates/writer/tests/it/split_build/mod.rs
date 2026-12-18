//! docs/specs/unit-split-build: the two halves of a unit, built from its
//! published commit and published at term 1 with no writer.

#![allow(clippy::disallowed_methods)]
// ARITH: test sizes are small; an overflow panics the test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use lucene_codecs::stored_fields::{StoredFieldVisitor, VisitStatus};
use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_index::segment_infos;
use lucene_search::directory_reader::DirectoryReader;
use lucene_search::reader::LeafReader;
use lucene_store::ByteBuffersDirectory;
use oss_blob::SwapOutcome;
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_cluster::routing::{ShardMode, Split, UnitLayout};
use oss_format::{CommitManifest, ShardRef};
use oss_testkit::TempDir;
use oss_writer::index::{Expect, LOCAL_CHECKPOINT_KEY, MergeGate, MergeGuard, Shard};
use oss_writer::mapping::{Mapping, ParseOptions};
use oss_writer::publish::{CommitRegister, PublishError, RegisterValue, ShardPublisher};
use oss_writer::split::{SplitError, SplitIndex, build, reservation};
use oss_writer::takeover::restore;

mod limits;
mod publish;
mod tail;

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

const INDEX: SplitIndex<'static> = SplitIndex {
    name: "logs",
    uuid: "u1",
};

const NESTED: &str = r#"{"properties":{"t":{"type":"keyword"},"c":{"type":"nested","properties":{"w":{"type":"keyword"}}}}}"#;

fn unit(shard: u32) -> ShardRef<'static> {
    ShardRef {
        index: INDEX.name,
        uuid: INDEX.uuid,
        shard,
    }
}

fn plain() -> Mapping {
    Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping")
}

fn nested() -> Mapping {
    let on = ParseOptions {
        nested: true,
        ..ParseOptions::default()
    };
    Mapping::parse_with(NESTED.as_bytes(), on).expect("mapping")
}

fn shard<'d>(dir: &'d ByteBuffersDirectory, mapping: Mapping, term: i64) -> Shard<'d> {
    let mut w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    Shard::new(dir, w, mapping, term, Box::new(|| 0)).expect("shard")
}

fn store() -> Arc<dyn BlobStore> {
    Arc::new(Emulator::new(1 << 30, 7))
}

fn emulator() -> (Arc<Emulator>, Arc<dyn BlobStore>) {
    let st = Arc::new(Emulator::new(1 << 30, 7));
    let dynamic = Arc::clone(&st) as Arc<dyn BlobStore>;
    (st, dynamic)
}

/// Unit 0 of an adaptive index, and its split.
fn plan() -> (UnitLayout, Split) {
    let layout = UnitLayout::initial(ShardMode::Adaptive, 4).expect("layout");
    let split = layout.plan_split(0).expect("split");
    (layout, split)
}

/// Each write of `writes` applied to unit 0, a refresh and a publish as
/// `node-1` at term 3 after each batch; returns the parent's live ids with
/// their routing value.
enum Write<'a> {
    Index(&'a str, Option<&'a str>, &'a str),
    Delete(&'a str),
    Refresh,
}

fn publish_parent(st: &Arc<dyn BlobStore>, mapping: Mapping, writes: &[Write<'_>]) -> i64 {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir, mapping, 3);
    let mut p = ShardPublisher::new(Arc::clone(st), "", &unit(0)).expect("publisher");
    let mut at = 1u64;
    let mut publish = |s: &mut Shard<'_>| {
        s.refresh().expect("refresh");
        let files = s.committed_files().expect("files");
        p.publish(&dir, &files, 3, "node-1", 0, at)
            .expect("published");
        at += 1;
    };
    for w in writes {
        match w {
            Write::Index(id, routing, source) => {
                s.index_routed(id, source.as_bytes(), *routing, false, &Expect::default())
                    .unwrap_or_else(|e| panic!("{id}: {e:?}"));
            }
            Write::Delete(id) => {
                s.delete(id, &Expect::default())
                    .unwrap_or_else(|e| panic!("{id}: {e:?}"));
            }
            Write::Refresh => publish(&mut s),
        }
    }
    publish(&mut s);
    s.max_seq_no()
}

/// Every live document of `dir`: its decoded id (none for a nested child).
struct Ids {
    field: Option<i32>,
    id: Option<String>,
}

impl StoredFieldVisitor for Ids {
    fn needs_field(&mut self, number: i32) -> lucene_codecs::stored_fields::Result<VisitStatus> {
        Ok(if Some(number) == self.field {
            VisitStatus::Yes
        } else {
            VisitStatus::No
        })
    }

    fn binary_field(&mut self, _: i32, value: &[u8]) -> lucene_codecs::stored_fields::Result<()> {
        self.id = oss_doc::lucene::decode_id(value);
        Ok(())
    }
}

fn live_docs(dir: &ByteBuffersDirectory) -> Vec<Option<String>> {
    let reader = DirectoryReader::open(dir).expect("open");
    let mut out = Vec::new();
    for segment in reader.segment_readers() {
        let mut soft = segment.numeric_doc_values("__soft_deletes").expect("reads");
        let live = segment.live_docs();
        let mut ids = Ids {
            field: segment.field_infos().field_by_name("_id").map(|f| f.number),
            id: None,
        };
        for doc in 0..segment.max_doc {
            let gone = match soft.as_mut() {
                Some(dv) => dv.advance_exact(doc).expect("advances"),
                None => false,
            };
            if gone || !live.is_none_or(|b| b.get_doc(doc)) {
                continue;
            }
            ids.id = None;
            let _ = segment
                .visit_stored_document(doc, &mut ids)
                .expect("visits");
            out.push(ids.id.clone());
        }
    }
    out
}

fn restored(st: &Arc<dyn BlobStore>, shard: u32) -> ByteBuffersDirectory {
    let dir = ByteBuffersDirectory::new();
    let registers = oss_blob::state::BlobState::new(Arc::clone(st));
    restore(
        &registers,
        st.as_ref(),
        "",
        &unit(shard),
        &dir,
        &mut vec![0u8; 1 << 16],
    )
    .expect("restores")
    .expect("a commit");
    dir
}

fn manifest_of(st: &Arc<dyn BlobStore>, shard: u32) -> (Vec<u8>, u64) {
    let mut buf = vec![0u8; 1 << 20];
    let key = unit(shard).manifest_key("").expect("key");
    let read = st
        .read_register(&key, &mut buf)
        .expect("reads")
        .expect("a register");
    buf.truncate(read.len);
    (buf, read.generation)
}

/// Grants any reservation up to its cap.
struct Gate(u64);

impl MergeGate for Gate {
    fn try_start(&self, bytes: u64) -> Option<Box<dyn MergeGuard>> {
        (bytes <= self.0).then(|| Box::new(()) as Box<dyn MergeGuard>)
    }
}

fn run(st: &Arc<dyn BlobStore>, mapping: &Mapping) -> Result<oss_writer::split::Built, SplitError> {
    run_gated(st, mapping, &Gate(u64::MAX))
}

fn run_gated(
    st: &Arc<dyn BlobStore>,
    mapping: &Mapping,
    gate: &dyn MergeGate,
) -> Result<oss_writer::split::Built, SplitError> {
    run_admitted(st, mapping, gate, &mut |_, _| Ok(()))
}

fn run_admitted(
    st: &Arc<dyn BlobStore>,
    mapping: &Mapping,
    gate: &dyn MergeGate,
    admit: &mut dyn FnMut(u64, u64) -> Result<(), String>,
) -> Result<oss_writer::split::Built, SplitError> {
    let (layout, split) = plan();
    let scratch = TempDir::new("split-build");
    build(
        st,
        "",
        INDEX,
        &layout,
        split,
        mapping,
        scratch.path(),
        &mut vec![0u8; 1 << 16],
        gate,
        100,
        admit,
    )
}

fn parent_writes() -> (
    Vec<String>,
    Vec<Write<'static>>,
    BTreeMap<String, Option<String>>,
) {
    let ids: Vec<String> = (0..200).map(|i| format!("doc-{i}")).collect();
    let ids: &'static [String] = Box::leak(ids.into_boxed_slice());
    let routings = ["r1", "r2", "r3", "r4", "r5"];
    let mut writes = Vec::new();
    let mut live = BTreeMap::new();
    for (i, id) in ids.iter().enumerate() {
        let routing = (i % 7 == 0).then(|| routings[i % routings.len()]);
        writes.push(Write::Index(id, routing, r#"{"n":1}"#));
        live.insert(id.clone(), routing.map(str::to_owned));
        if i % 50 == 49 {
            writes.push(Write::Refresh);
        }
    }
    // Thirty deleted, twenty updated (their old versions soft-deleted).
    for id in ids.iter().skip(10).step_by(6).take(30) {
        writes.push(Write::Delete(id));
        live.remove(id);
    }
    writes.push(Write::Refresh);
    for id in ids.iter().skip(13).step_by(9).take(20) {
        if let Some(routing) = live.get(id).cloned() {
            let routing: Option<&'static str> = routing.map(|r| &*Box::leak(r.into_boxed_str()));
            writes.push(Write::Index(id, routing, r#"{"n":2}"#));
        }
    }
    writes.push(Write::Refresh);
    // A segment whose every document is deleted.
    let gone: &'static [String] = Box::leak(
        (0..5)
            .map(|i| format!("gone-{i}"))
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    for id in gone {
        writes.push(Write::Index(id, None, r#"{"n":3}"#));
    }
    writes.push(Write::Refresh);
    for id in gone {
        writes.push(Write::Delete(id));
    }
    (ids.to_vec(), writes, live)
}

#[test]
fn the_halves_hold_exactly_the_parents_live_documents_each_where_its_routing_goes() {
    let st = store();
    let (_, writes, live) = parent_writes();
    publish_parent(&st, plain(), &writes);
    let parent = DirectoryReader::open(&restored(&st, 0)).expect("open");
    assert!(
        parent.segment_readers().iter().any(|s| {
            let mut soft = s.numeric_doc_values("__soft_deletes").expect("reads");
            (0..s.max_doc).all(|d| {
                !s.live_docs().is_none_or(|b| b.get_doc(d))
                    || soft
                        .as_mut()
                        .is_some_and(|dv| dv.advance_exact(d).expect("advances"))
            })
        }),
        "the parent's commit holds a segment whose every document is deleted"
    );
    let built = run(&st, &plain()).expect("built");
    let (layout, split) = plan();
    let after = layout.apply(split).expect("applied");
    let mut seen = BTreeSet::new();
    for half in [built.left, built.right] {
        let docs = live_docs(&restored(&st, half.unit));
        assert_eq!(docs.len() as u64, half.docs, "unit {}", half.unit);
        for id in docs {
            let id = id.expect("a root document");
            let routing = live
                .get(&id)
                .unwrap_or_else(|| panic!("{id} is not live in the parent"));
            let goes = after.unit_for_routing(routing.as_deref().unwrap_or(&id)).id;
            assert_eq!(goes, half.unit, "{id} is in the wrong half");
            assert!(seen.insert(id.clone()), "{id} is in both halves");
        }
    }
    let expected: BTreeSet<String> = live.keys().cloned().collect();
    assert_eq!(seen, expected);
    assert!(
        built.left.docs > 0 && built.right.docs > 0,
        "both halves hold documents"
    );
}

#[test]
fn a_nested_block_goes_whole_with_its_parent_document() {
    let st = store();
    let mut writes = Vec::new();
    let mut children = BTreeMap::new();
    let ids: &'static [String] = Box::leak(
        (0..40)
            .map(|i| format!("p{i}"))
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    for (i, id) in ids.iter().enumerate() {
        let kids = i % 4;
        let c: Vec<String> = (0..kids).map(|k| format!(r#"{{"w":"{k}"}}"#)).collect();
        let source = format!(r#"{{"t":"{id}","c":[{}]}}"#, c.join(","));
        writes.push(Write::Index(id, None, Box::leak(source.into_boxed_str())));
        children.insert(id.clone(), kids);
        if i == 19 {
            writes.push(Write::Refresh);
        }
    }
    publish_parent(&st, nested(), &writes);
    let built = run(&st, &nested()).expect("built");
    let mut roots = 0;
    for half in [built.left, built.right] {
        let docs = live_docs(&restored(&st, half.unit));
        let mut pending = 0;
        for doc in &docs {
            match doc {
                None => pending += 1,
                Some(id) => {
                    assert_eq!(pending, children[id], "{id}'s children came with it");
                    pending = 0;
                    roots += 1;
                }
            }
        }
        assert_eq!(pending, 0, "no child is left without its document");
    }
    assert_eq!(roots, 40);
}

#[test]
fn the_halves_carry_the_parents_commit_data_and_continue_its_sequence_numbers() {
    let st = store();
    let writes = [
        Write::Index("a", None, r#"{"n":1}"#),
        Write::Index("b", None, r#"{"n":1}"#),
        Write::Index("c", None, r#"{"n":1}"#),
        Write::Delete("b"),
    ];
    let max_seq_no = publish_parent(&st, plain(), &writes);
    let parent = restored(&st, 0);
    let parent_data = segment_infos::read_latest(&parent)
        .expect("infos")
        .user_data;
    let built = run(&st, &plain()).expect("built");
    let checkpoint = parent_data
        .iter()
        .find(|(k, _)| k == LOCAL_CHECKPOINT_KEY)
        .map(|(_, v)| v.parse::<i64>().expect("number"));
    assert_eq!(Some(built.checkpoint), checkpoint);
    assert_eq!(built.checkpoint, max_seq_no);
    for half in [built.left, built.right] {
        let dir = restored(&st, half.unit);
        let data = segment_infos::read_latest(&dir).expect("infos").user_data;
        assert_eq!(data, parent_data, "unit {}", half.unit);
        let mut s = shard(&dir, plain(), 1);
        let next = s
            .index("z", br#"{"n":1}"#, false, &Expect::default())
            .expect("indexed");
        assert_eq!(next.seq_no, max_seq_no + 1);
    }
}
