//! A `wildcard` field keeps its trigram format through a takeover and a merge.

#![allow(clippy::disallowed_methods)]

use std::sync::Arc;

use lucene_search::directory_reader::DirectoryReader;
use lucene_store::ByteBuffersDirectory;
use oss_writer::index::knn::open_writer;
use oss_writer::index::{Expect, MergeGate, MergeGuard, MergeSettings, Shard};
use oss_writer::mapping::{Mapping, ParseOptions};

const MAPPING: &str = r#"{"properties":{"line":{"type":"wildcard"},"other":{"type":"keyword"}}}"#;
const FORMAT_KEY: &str = "PerFieldDocValuesFormat.format";

struct Open;

impl MergeGate for Open {
    fn try_start(&self, _: u64) -> Option<Box<dyn MergeGuard>> {
        Some(Box::new(()))
    }
}

fn mapping() -> Mapping {
    Mapping::parse_with(
        MAPPING.as_bytes(),
        ParseOptions {
            wildcard: true,
            ..ParseOptions::default()
        },
    )
    .expect("mapping")
}

fn format_of(dir: &ByteBuffersDirectory) -> Vec<(usize, Option<String>)> {
    let reader = DirectoryReader::open(dir).expect("open");
    reader
        .segment_readers()
        .iter()
        .map(|s| {
            let info = s.field_infos().field_by_name("line").expect("line");
            let format = info
                .attributes
                .iter()
                .find(|(k, _)| k == FORMAT_KEY)
                .map(|(_, v)| v.clone());
            (s.max_doc as usize, format)
        })
        .collect()
}

// docs/specs/wildcard-field AC-3
#[test]
fn a_merge_after_a_takeover_before_any_new_wildcard_value_keeps_the_trigram_format() {
    let dir = ByteBuffersDirectory::new();
    {
        let mapping = mapping();
        let (writer, derived) = open_writer(&dir, &mapping).expect("writer");
        let mut shard = Shard::new(&dir, writer, mapping, 1, Box::new(|| 0))
            .expect("shard")
            .with_derived_source(derived);
        for i in 0..4 {
            let body = format!(r#"{{"line":"GET /a/{i}/index.html 200"}}"#);
            shard
                .index(&i.to_string(), body.as_bytes(), false, &Expect::default())
                .expect("indexed");
            shard.refresh().expect("refresh");
        }
    }
    assert!(
        format_of(&dir)
            .iter()
            .all(|(_, f)| f.as_deref() == Some("Substring90")),
        "written as the trigram format: {:?}",
        format_of(&dir)
    );
    // A new owner opens the same directory and merges before it sees a `line`.
    let mapping = mapping();
    let (writer, derived) = open_writer(&dir, &mapping).expect("reopened writer");
    let mut shard = Shard::new(&dir, writer, mapping, 1, Box::new(|| 0))
        .expect("shard")
        .with_derived_source(derived)
        .with_merging(
            MergeSettings {
                segments_per_tier: 2,
                max_merge_at_once: 4,
                max_merged_segment_bytes: 64 << 20,
            },
            Arc::new(Open),
        );
    for i in 10..14 {
        let body = format!(r#"{{"other":"k{i}"}}"#);
        shard
            .index(&i.to_string(), body.as_bytes(), false, &Expect::default())
            .expect("indexed");
        shard.refresh().expect("refresh");
    }
    let formats = format_of(&dir);
    assert!(formats.len() < 8, "a merge ran: {formats:?}");
    assert!(
        formats
            .iter()
            .filter(|(docs, _)| *docs > 1)
            .all(|(_, f)| f.as_deref() == Some("Substring90")),
        "merged output keeps the trigram format: {formats:?}"
    );
}
