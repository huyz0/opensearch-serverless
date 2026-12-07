//! A k-NN shard merges its segments and keeps every vector.

#![allow(clippy::disallowed_methods)]

use std::sync::Arc;

use lucene_search::directory_reader::DirectoryReader;
use lucene_search::reader::LeafReader;
use lucene_store::ByteBuffersDirectory;
use oss_writer::index::knn::{WriterFormat, open_writer, open_writer_with_format};
use oss_writer::index::{Expect, MergeGate, MergeGuard, MergeSettings, Shard};
use oss_writer::mapping::{Mapping, ParseOptions};

const MAPPING: &str = r#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"lucene","space_type":"l2","parameters":{"m":4,"ef_construction":20}}}}}"#;

struct Open;

impl MergeGate for Open {
    fn try_start(&self, _: u64) -> Option<Box<dyn MergeGuard>> {
        Some(Box::new(()))
    }
}

// docs/specs/writer-segment-merge AC-2
#[test]
fn a_merged_knn_shard_holds_every_vector_in_fewer_segments() {
    let mapping = Mapping::parse_with(
        MAPPING.as_bytes(),
        ParseOptions {
            knn: Some(true),
            ..ParseOptions::default()
        },
    )
    .expect("mapping");
    let dir = ByteBuffersDirectory::new();
    let (writer, derived) = open_writer(&dir, &mapping).expect("writer");
    let mut shard = Shard::new(&dir, writer, mapping, 1, Box::new(|| 0))
        .expect("shard")
        .with_derived_source(derived)
        .with_merging(
            MergeSettings {
                segments_per_tier: 4,
                max_merge_at_once: 4,
                max_merged_segment_bytes: 64 << 20,
            },
            Arc::new(Open),
        );
    for i in 0..40u32 {
        let body = format!("{{\"v\":[{i},{},{}]}}", i + 1, i + 2);
        shard
            .index(&i.to_string(), body.as_bytes(), false, &Expect::default())
            .expect("indexed");
        shard.refresh().expect("refresh");
    }
    let reader = DirectoryReader::open(&dir).expect("open");
    let segments = reader.segment_readers();
    assert!(segments.len() < 20, "{} segments", segments.len());
    let mut firsts = Vec::new();
    for segment in segments {
        let number = segment
            .field_infos()
            .fields
            .iter()
            .find(|f| f.name == "v")
            .expect("field v")
            .number;
        let (flat, _graph) = segment
            .knn_vectors_for(number)
            .expect("vector files")
            .expect("a field with vectors");
        let values = flat.float_vector_values(number).expect("values");
        let all = values.all_vectors().expect("vectors");
        firsts.extend(all.chunks(3).map(|v| v[0] as u32));
    }
    firsts.sort_unstable();
    assert_eq!(firsts, (0..40).collect::<Vec<u32>>(), "every vector, once");
}

#[test]
fn a_reopened_exact_only_index_merges_binary_vectors_without_ann_files() {
    let mapping = Mapping::parse_with(
        br#"{"properties":{"v":{"type":"knn_vector","dimension":2}}}"#,
        ParseOptions {
            knn: Some(false),
            ..ParseOptions::default()
        },
    )
    .expect("mapping");
    let stored = mapping.to_json();
    let dir = ByteBuffersDirectory::new();
    for start in [0u16, 20] {
        let mapping = Mapping::from_descriptor(Some(&stored)).expect("stored mapping");
        let (writer, derived) = open_writer_with_format(
            &dir,
            &mapping,
            WriterFormat {
                index_knn: false,
                ..WriterFormat::default()
            },
        )
        .expect("writer");
        assert!(!derived);
        let mut shard = Shard::new(&dir, writer, mapping, 1, Box::new(|| 0))
            .expect("shard")
            .with_exact_knn()
            .with_merging(
                MergeSettings {
                    segments_per_tier: 4,
                    max_merge_at_once: 4,
                    max_merged_segment_bytes: 64 << 20,
                },
                Arc::new(Open),
            );
        for i in start..start.saturating_add(20) {
            let body = format!(r#"{{"v":[{i},-2.5]}}"#);
            shard
                .index(&i.to_string(), body.as_bytes(), false, &Expect::default())
                .expect("indexed");
            shard.refresh().expect("refresh");
        }
    }
    let reader = DirectoryReader::open(&dir).expect("open");
    let segments = reader.segment_readers();
    assert!(segments.len() < 20, "{} segments", segments.len());
    let mut observed = Vec::new();
    for segment in segments {
        let info = segment.field_infos().field_by_name("v").expect("field v");
        assert_eq!(info.vector_dimension, 0);
        assert!(segment.knn_vectors_for(info.number).unwrap().is_none());
        let mut values = segment.binary_doc_values("v").unwrap().unwrap();
        for doc in 0..segment.max_doc {
            assert!(values.advance_exact(doc).unwrap());
            let bytes = values.binary_value();
            observed.push(u32::from_be_bytes(bytes[..4].try_into().unwrap()));
            assert_eq!(&bytes[4..], &(-2.5f32).to_be_bytes());
        }
    }
    observed.sort_unstable();
    assert_eq!(
        observed,
        (0..40u16)
            .map(|i| f32::from(i).to_bits())
            .collect::<Vec<_>>()
    );
}
