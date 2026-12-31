//! A stock shard writing as its index's settings say: the analyzers
//! `index.analysis` defines and the vector format `index.knn` picks, kept
//! across a reopen that replays the translog.

use std::sync::Arc;

use lucene_index::{segment_info, segment_infos};
use lucene_search::reader::LeafReader;
use lucene_store::{ByteBuffersDirectory, Directory};
use oss_doc::lucene::custom::Registry;
use oss_doc::mapping::Mapping;
use oss_shard_engine::Expect;
use oss_shard_engine::knn::{StoredFieldsCodec, WriterFormat};
use oss_stock_engine::engine::{LocalShard, Schema};
use oss_stock_engine::recovery::{RecoveryTarget, last_commit_metadata, recovery_diff};
use oss_stock_engine::translog::{MemDisk, TranslogDisk};
use oss_stock_wire::gateway::store::MetadataSnapshot;

/// A text field analysed whole and lowercased by an analyzer the index
/// defines, beside an exact-only vector field.
fn schema(index_knn: bool) -> Schema {
    let mapping = Mapping::from_stock(
        Some(
            r#"{"properties":{"t":{"type":"text","analyzer":"whole"},"v":{"type":"knn_vector","dimension":2}}}"#,
        ),
        index_knn,
    )
    .expect("mapping");
    let setting = |k: &str, v: &str| (k.to_owned(), vec![v.to_owned()]);
    let registry = Registry::from_settings(&[
        setting("index.analysis.analyzer.whole.tokenizer", "keyword"),
        setting("index.analysis.analyzer.whole.filter", "lowercase"),
    ])
    .expect("analysis");
    Schema {
        mapping: Arc::new(mapping),
        format: WriterFormat {
            index_knn,
            ..WriterFormat::default()
        },
        analysis: Some(Arc::new(registry)),
        merging: None,
        takes_merges: false,
    }
}

fn doc_freq(shard: &LocalShard<'_>, field: &str, term: &[u8]) -> i32 {
    shard
        .shard()
        .last_reader()
        .expect("refreshed")
        .segment_readers()
        .iter()
        .map(|s| s.doc_freq(field, term).expect("df"))
        .sum()
}

fn write(shard: &mut LocalShard<'_>, id: &str, text: &str) {
    let body = format!(r#"{{"t":"{text}","v":[1.0,2.0]}}"#);
    shard
        .index(id, body.as_bytes(), None, false, &Expect::default())
        .expect("indexed");
}

#[test]
fn a_shard_indexes_text_with_the_analyzers_its_index_defines_and_keeps_them_on_reopen() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let as_disk = || -> Arc<dyn TranslogDisk> { disk.clone() };
    let mut shard =
        LocalShard::create(&dir, as_disk(), schema(false), 1, Box::new(|| 0)).expect("creates");
    write(&mut shard, "a", "Hello World");
    shard.refresh().expect("refresh");
    assert_eq!(doc_freq(&shard, "t", b"hello world"), 1, "one whole term");
    assert_eq!(
        doc_freq(&shard, "t", b"hello"),
        0,
        "not the standard analyzer"
    );
    // Only in the translog: the reopen replays it with the same schema.
    write(&mut shard, "b", "Hello World");
    shard.set_global_checkpoint(1);
    shard.sync().expect("syncs");
    let kept = shard.schema();
    assert!(kept.analysis.is_some() && !kept.format.index_knn);
    drop(shard);
    let (mut shard, replayed) =
        LocalShard::open(&dir, as_disk(), kept, 1, Box::new(|| 0)).expect("reopens");
    assert_eq!(replayed, 1);
    shard.refresh().expect("refresh");
    assert_eq!(doc_freq(&shard, "t", b"hello world"), 2);
}

#[test]
fn vectors_are_exact_only_unless_the_index_builds_graphs() {
    for index_knn in [false, true] {
        let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
        let mut shard = LocalShard::create(
            &dir,
            disk as Arc<dyn TranslogDisk>,
            schema(index_knn),
            1,
            Box::new(|| 0),
        )
        .expect("creates");
        write(&mut shard, "a", "x");
        shard.refresh().expect("refresh");
        let reader = shard.shard().last_reader().expect("refreshed");
        for segment in reader.segment_readers() {
            let info = segment.field_infos().field_by_name("v").expect("field v");
            assert_eq!(
                info.vector_dimension != 0,
                index_knn,
                "index.knn {index_knn}"
            );
            assert_eq!(
                segment.binary_doc_values("v").expect("dv").is_some(),
                !index_knn,
                "binary vectors at index.knn {index_knn}"
            );
        }
    }
}

/// The stored-fields mode each segment of `dir`'s last commit records.
fn stored_modes(dir: &dyn Directory) -> Vec<String> {
    let infos = segment_infos::read_latest(dir).expect("a commit");
    infos
        .segments
        .iter()
        .map(|seg| {
            let name = format!("{}.si", seg.segment_name);
            let bytes = dir.open(&name).expect("si").to_vec();
            let info = segment_info::parse(&bytes, &seg.segment_id).expect("parses");
            info.attributes
                .iter()
                .find(|(k, _)| k == "Lucene90StoredFieldsFormat.mode")
                .map(|(_, v)| v.clone())
                .expect("a mode")
        })
        .collect()
}

#[test]
fn segments_record_the_stored_field_codec_the_index_names() {
    for (codec, mode) in [
        (StoredFieldsCodec::Default, "BEST_SPEED"),
        (StoredFieldsCodec::BestCompression, "BEST_COMPRESSION"),
    ] {
        let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
        let mut schema = schema(false);
        schema.format.stored_fields = codec;
        let mut shard = LocalShard::create(
            &dir,
            disk as Arc<dyn TranslogDisk>,
            schema,
            1,
            Box::new(|| 0),
        )
        .expect("creates");
        write(&mut shard, "a", "x");
        shard.refresh().expect("refresh");
        assert_eq!(stored_modes(&dir), [mode], "{codec:?}");
    }
}

#[test]
fn a_recovering_copy_replays_operations_with_the_analyzers_it_was_given() {
    let (source_dir, source_disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut source = LocalShard::create(
        &source_dir,
        source_disk as Arc<dyn TranslogDisk>,
        schema(false),
        1,
        Box::new(|| 0),
    )
    .expect("creates");
    write(&mut source, "a", "Hello World");
    source.set_global_checkpoint(0);
    source.flush(true).expect("flush");
    // Above the commit: sent as an operation, not a file.
    write(&mut source, "b", "Hello World");
    source.set_global_checkpoint(1);
    source.sync().expect("syncs");
    let md = last_commit_metadata(&source_dir)
        .expect("reads")
        .expect("a commit");
    let mut ops = Vec::new();
    let mut snapshot = source.translog_snapshot(1, i64::MAX).expect("snapshot");
    while let Some(op) = snapshot.next().expect("reads") {
        ops.push(op);
    }
    drop(snapshot);
    assert_eq!(ops.len(), 1);

    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut target = RecoveryTarget::new(
        &dir,
        disk as Arc<dyn TranslogDisk>,
        schema(false),
        1,
        Box::new(|| 0),
        "r1",
        1 << 20,
    );
    target.files_info().expect("info");
    for file in recovery_diff(&md, &MetadataSnapshot::default()).missing {
        let bytes = source_dir.open(&file.name).expect("opens").to_vec();
        target.file_chunk(&file, 0, bytes, true).expect("lands");
    }
    target.clean_files(&md, 1).expect("cleans");
    target.prepare_for_translog().expect("opens");
    target.index_translog_ops(&ops, -1).expect("applies");
    target.finalize(1, 1).expect("finalizes");
    let mut shard = target.into_shard().expect("hands over");
    shard.refresh().expect("refresh");
    assert_eq!(
        doc_freq(&shard, "t", b"hello world"),
        2,
        "the replayed one too"
    );
    assert!(shard.schema().analysis.is_some());
}
