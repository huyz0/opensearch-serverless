//! A stock shard's faiss HNSW fields written as the stock k-NN plugin writes
//! them: a `.faiss` index a field and segment recording the mapped
//! `ef_search`, and the `FieldInfo` attributes Java gives the field, so a
//! Java copy recovered from these files searches them through faiss. A
//! lucene-engine field and a byte field keep the Lucene HNSW graph.

use std::collections::BTreeMap;
use std::sync::Arc;

use lucene_store::{ByteBuffersDirectory, Directory};
use oss_doc::mapping::Mapping;
use oss_shard_engine::Expect;
use oss_shard_engine::knn::WriterFormat;
use oss_stock_engine::engine::{LocalShard, Schema};
use oss_stock_engine::translog::{MemDisk, TranslogDisk};

/// `a` the k-NN default (faiss HNSW, l2), `c` the default in cosine, `i` an
/// explicit faiss method; `l` names the lucene engine and `q` holds bytes,
/// both of which keep the Lucene HNSW graph.
const MAPPING: &str = r#"{"properties":{
  "a":{"type":"knn_vector","dimension":4},
  "c":{"type":"knn_vector","dimension":4,"space_type":"cosinesimil"},
  "i":{"type":"knn_vector","dimension":4,"method":{"engine":"faiss","space_type":"innerproduct","name":"hnsw","parameters":{"ef_search":50,"ef_construction":64,"m":8}}},
  "l":{"type":"knn_vector","dimension":4,"method":{"engine":"lucene","space_type":"l2","name":"hnsw"}},
  "q":{"type":"knn_vector","dimension":4,"data_type":"byte"}
}}"#;

/// The attributes stock 3.10.0 gave `a`, `c` and `i` of an index mapped as
/// [`MAPPING`] (recorded from the rig with a Java FieldInfos dump), less
/// `PerFieldKnnVectorsFormat.suffix`, which numbers the formats a segment holds.
const JAVA: [(&str, &str); 3] = [
    (
        "a",
        r#"PerFieldKnnVectorsFormat.format=NativeEngines990KnnVectorsFormat, data_type=float, dimension=4, engine=faiss, knn_field=true, parameters={"index_description":"HNSW16,Flat","spaceType":"l2","name":"hnsw","data_type":"float","parameters":{"ef_search":100,"ef_construction":100,"m":16,"encoder":{"name":"flat","parameters":{}}}}, spaceType=l2"#,
    ),
    (
        "c",
        r#"PerFieldKnnVectorsFormat.format=NativeEngines990KnnVectorsFormat, data_type=float, dimension=4, engine=faiss, knn_field=true, parameters={"index_description":"HNSW16,Flat","spaceType":"innerproduct","name":"hnsw","data_type":"float","parameters":{"ef_search":100,"ef_construction":100,"m":16,"encoder":{"name":"flat","parameters":{}}}}, spaceType=cosinesimil"#,
    ),
    (
        "i",
        r#"PerFieldKnnVectorsFormat.format=NativeEngines990KnnVectorsFormat, data_type=float, dimension=4, engine=faiss, knn_field=true, parameters={"index_description":"HNSW8,Flat","spaceType":"innerproduct","name":"hnsw","data_type":"float","parameters":{"ef_search":50,"ef_construction":64,"m":8,"encoder":{"name":"flat","parameters":{}}}}, spaceType=innerproduct"#,
    ),
];

const DOCS: usize = 40;

fn schema() -> Schema {
    Schema {
        mapping: Arc::new(Mapping::from_stock(Some(MAPPING), true).expect("mapping")),
        format: WriterFormat {
            index_knn: true,
            ..WriterFormat::default()
        },
        analysis: None,
        merging: None,
        takes_merges: false,
    }
}

fn vector(i: usize) -> [f32; 4] {
    #[allow(clippy::cast_precision_loss)]
    let x = i as f32;
    [
        x.sin(),
        x.cos(),
        (x * 0.37).sin() + 0.1,
        0.5 - (x * 0.11).cos(),
    ]
}

/// A shard of [`DOCS`] documents in one segment.
fn written(dir: &ByteBuffersDirectory) -> LocalShard<'_> {
    let disk = Arc::new(MemDisk::new()) as Arc<dyn TranslogDisk>;
    let mut shard = LocalShard::create(dir, disk, schema(), 1, Box::new(|| 0)).expect("creates");
    for i in 0..DOCS {
        let v = format!("{:?}", vector(i));
        let body = format!(r#"{{"a":{v},"c":{v},"i":{v},"l":{v},"q":[1,-2,3,4]}}"#);
        shard
            .index(
                &i.to_string(),
                body.as_bytes(),
                None,
                false,
                &Expect::default(),
            )
            .expect("indexed");
    }
    shard.refresh().expect("refresh");
    shard
}

/// The `efSearch`, id count, metric and level-0 neighbour slots (`2 * m`) of
/// a stock `.faiss` file: faiss's bytes, then a 16-byte Lucene footer.
fn recorded(bytes: &[u8]) -> (i32, usize, lucene_faiss::Metric, i32) {
    let index =
        lucene_faiss::read_index(&bytes[..bytes.len().saturating_sub(16)]).expect("faiss index");
    let lucene_faiss::Index::IdMap { sub, ids } = index else {
        panic!("not an id map");
    };
    let lucene_faiss::Index::Hnsw { hnsw, storage } = *sub else {
        panic!("not an HNSW over flat vectors");
    };
    let slots = hnsw.cum_nneighbor_per_level.get(1).copied().unwrap_or(0);
    (hnsw.ef_search, ids.len(), storage.metric, slots)
}

#[test]
fn faiss_fields_write_the_files_and_attributes_java_writes() {
    let dir = ByteBuffersDirectory::new();
    let shard = written(&dir);
    let files = dir.list_all().expect("list");
    let native: BTreeMap<String, String> = files
        .iter()
        .filter(|f| f.ends_with(".faiss") || f.ends_with(".faissc"))
        .map(|f| {
            let field = f.trim_end_matches('c').trim_end_matches(".faiss");
            let field = field.rsplit('_').next().expect("field").to_owned();
            (field, f.clone())
        })
        .collect();
    assert_eq!(
        native.keys().map(String::as_str).collect::<Vec<_>>(),
        ["a", "c", "i"],
        "{files:?}"
    );
    use lucene_faiss::Metric::{InnerProduct, L2};
    for (field, ef, metric, m) in [
        ("a", 100, L2, 16),
        ("c", 100, InnerProduct, 16),
        ("i", 50, InnerProduct, 8),
    ] {
        let bytes = dir.open(&native[field]).expect("open").to_vec();
        assert_eq!(recorded(&bytes), (ef, DOCS, metric, 2 * m), "{field}");
    }
    let reader = shard.shard().last_reader().expect("refreshed");
    let segment = &reader.segment_readers()[0];
    let infos = segment.field_infos();
    for (field, java) in JAVA {
        let info = infos.field_by_name(field).expect("field");
        let mut attributes: Vec<_> = info
            .attributes
            .iter()
            .filter(|(k, _)| k != "PerFieldKnnVectorsFormat.suffix")
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        attributes.sort();
        assert_eq!(attributes.join(", "), java, "{field}");
    }
    for field in ["l", "q"] {
        let info = infos.field_by_name(field).expect("field");
        assert!(
            info.attributes
                .iter()
                .all(|(k, v)| k != "engine" && v != "NativeEngines990KnnVectorsFormat"),
            "{field}: {:?}",
            info.attributes
        );
    }
}

#[test]
fn a_reopened_shard_keeps_writing_stock_faiss_files() {
    let dir = ByteBuffersDirectory::new();
    let disk = Arc::new(MemDisk::new());
    let as_disk = || -> Arc<dyn TranslogDisk> { disk.clone() };
    let mut shard =
        LocalShard::create(&dir, as_disk(), schema(), 1, Box::new(|| 0)).expect("creates");
    let v = format!("{:?}", vector(1));
    let body = format!(r#"{{"a":{v},"c":{v},"i":{v},"l":{v},"q":[1,-2,3,4]}}"#);
    shard
        .index("0", body.as_bytes(), None, false, &Expect::default())
        .expect("indexed");
    shard.set_global_checkpoint(0);
    shard.flush(true).expect("flush");
    let kept = shard.schema();
    drop(shard);
    let (mut shard, _) =
        LocalShard::open(&dir, as_disk(), kept, 1, Box::new(|| 0)).expect("reopens");
    shard
        .index("1", body.as_bytes(), None, false, &Expect::default())
        .expect("indexed");
    shard.refresh().expect("refresh");
    let reader = shard.shard().last_reader().expect("refreshed");
    assert_eq!(reader.segment_readers().len(), 2);
    for segment in reader.segment_readers() {
        let info = segment.field_infos().field_by_name("a").expect("a");
        assert!(
            info.attributes
                .iter()
                .any(|(k, v)| k == "PerFieldKnnVectorsFormat.format"
                    && v == "NativeEngines990KnnVectorsFormat"),
            "{:?}",
            info.attributes
        );
    }
}

#[test]
fn a_field_added_by_a_document_keeps_the_stock_format() {
    let dir = ByteBuffersDirectory::new();
    let disk = Arc::new(MemDisk::new()) as Arc<dyn TranslogDisk>;
    let mut shard = LocalShard::create(&dir, disk, schema(), 1, Box::new(|| 0)).expect("creates");
    let v = format!("{:?}", vector(1));
    let body = format!(r#"{{"a":{v},"added":"grows the mapping"}}"#);
    shard
        .index("0", body.as_bytes(), None, false, &Expect::default())
        .expect("indexed");
    assert!(
        shard
            .schema()
            .mapping
            .leaves()
            .iter()
            .any(|(path, _)| path.as_str() == "added")
    );
    assert!(shard.schema().mapping.writes_stock_vectors());
    shard.refresh().expect("refresh");
    let reader = shard.shard().last_reader().expect("refreshed");
    let info = reader.segment_readers()[0]
        .field_infos()
        .field_by_name("a")
        .expect("a");
    assert!(
        info.attributes
            .iter()
            .any(|(k, v)| k == "engine" && v == "faiss"),
        "{:?}",
        info.attributes
    );
}

/// `index.knn.advanced.approximate_threshold` as the copy opened with it, and
/// as changed on the open copy: a segment of fewer vectors, or any under a
/// negative threshold, gets no `.faiss` file, and a reopen keeps the value.
#[test]
fn the_build_threshold_skips_the_stock_faiss_files() {
    let native = |dir: &ByteBuffersDirectory| {
        dir.list_all()
            .expect("list")
            .iter()
            .filter(|f| f.ends_with(".faiss") || f.ends_with(".faissc"))
            .count()
    };
    let dir = ByteBuffersDirectory::new();
    let disk = Arc::new(MemDisk::new());
    let as_disk = || -> Arc<dyn TranslogDisk> { disk.clone() };
    let mut opened = schema();
    opened.format.stock_faiss_build_threshold = i32::try_from(DOCS).unwrap() + 1;
    let mut shard =
        LocalShard::create(&dir, as_disk(), opened, 1, Box::new(|| 0)).expect("creates");
    let body = |i: usize| {
        let v = format!("{:?}", vector(i));
        format!(r#"{{"a":{v},"c":{v},"i":{v},"l":{v},"q":[1,-2,3,4]}}"#)
    };
    let write = |shard: &mut LocalShard<'_>, from: usize| {
        for i in from..from + DOCS {
            shard
                .index(
                    &i.to_string(),
                    body(i).as_bytes(),
                    None,
                    false,
                    &Expect::default(),
                )
                .expect("indexed");
        }
        shard.refresh().expect("refresh");
    };
    write(&mut shard, 0);
    assert_eq!(native(&dir), 0, "a segment under the threshold");
    shard.set_stock_faiss_build_threshold(0);
    write(&mut shard, DOCS);
    assert_eq!(native(&dir), 3, "one file a faiss field");
    shard.set_stock_faiss_build_threshold(-1);
    assert_eq!(shard.schema().format.stock_faiss_build_threshold, -1);
    write(&mut shard, 2 * DOCS);
    assert_eq!(native(&dir), 3, "none under -1");
}
