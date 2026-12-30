//! The live document of an id read from a published commit, from indices
//! written as a stock engine writes them: nested children carrying their
//! root's `_id`, `_seq_no` and `_version` but no `_primary_term`, custom
//! routing, and an id updated in a later segment.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use lucene_codecs::field_infos::{DocValuesSkipIndexType, DocValuesType, FieldInfo, IndexOptions};
use lucene_codecs::stored_fields::{FieldValue, StoredField};
use lucene_index::index_writer::{
    ExplicitDocument, ExplicitFields, IndexWriter, InvertedField, InvertedTerm,
};
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_doc::lucene::uid;
use oss_testkit::index::{Spec, doc_id};

use super::{PublishedDoc, published_doc};
use crate::test_shard::{TestShard, open, open_directory};

const ID: i32 = 0;
const SOURCE: i32 = 1;
const ROUTING: i32 = 2;
const SEQ_NO: i32 = 3;
const VERSION: i32 = 4;
const PRIMARY_TERM: i32 = 5;

/// One document: `_id` always, the rest as given; a root is a document
/// with a primary term.
struct Doc<'a> {
    id: &'a str,
    seq_no: i64,
    version: i64,
    primary_term: Option<i64>,
    source: Option<&'a str>,
    routing: Option<&'a str>,
}

fn lucene(doc: &Doc<'_>) -> ExplicitDocument {
    let id = uid(doc.id).expect("an id");
    let mut stored = Vec::new();
    if doc.primary_term.is_some() {
        stored.push(StoredField {
            field_number: ID,
            value: FieldValue::Binary(id.clone()),
        });
    }
    if let Some(source) = doc.source {
        stored.push(StoredField {
            field_number: SOURCE,
            value: FieldValue::Binary(source.as_bytes().to_vec()),
        });
    }
    if let Some(routing) = doc.routing {
        stored.push(StoredField {
            field_number: ROUTING,
            value: FieldValue::String(routing.to_owned()),
        });
    }
    let mut doc_values = vec![
        StoredField {
            field_number: SEQ_NO,
            value: FieldValue::Long(doc.seq_no),
        },
        StoredField {
            field_number: VERSION,
            value: FieldValue::Long(doc.version),
        },
    ];
    if let Some(term) = doc.primary_term {
        doc_values.push(StoredField {
            field_number: PRIMARY_TERM,
            value: FieldValue::Long(term),
        });
    }
    ExplicitDocument {
        stored,
        fields: ExplicitFields {
            inverted: vec![InvertedField {
                field_number: ID,
                terms: vec![InvertedTerm {
                    term: id,
                    freq: 1,
                    positions: Vec::new(),
                    offsets: Vec::new(),
                    payloads: Vec::new(),
                }]
                .into(),
                norm: None,
            }],
            doc_values,
            ..ExplicitFields::default()
        },
    }
}

/// A shard of `segments`, each a list of blocks, each written as one block.
fn shard(segments: &[&[&[Doc<'_>]]]) -> TestShard {
    let dir = ByteBuffersDirectory::new();
    {
        let version = LuceneVersion {
            major: 10,
            minor: 4,
            bugfix: 0,
        };
        let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", version).expect("a writer");
        w.enable_explicit_documents().expect("explicit documents");
        w.register_field(
            FieldInfo::new("_id", ID)
                .with_index_options(IndexOptions::Docs)
                .with_omit_norms(true),
        )
        .expect("_id");
        w.register_field(FieldInfo::new("_source", SOURCE))
            .expect("_source");
        w.register_field(FieldInfo::new("_routing", ROUTING))
            .expect("_routing");
        for (name, number) in [
            ("_seq_no", SEQ_NO),
            ("_version", VERSION),
            ("_primary_term", PRIMARY_TERM),
        ] {
            w.register_field(FieldInfo::new(name, number).with_doc_values(
                DocValuesType::Numeric,
                DocValuesSkipIndexType::None,
                -1,
            ))
            .expect("a numeric field");
        }
        for blocks in segments {
            for block in *blocks {
                let docs: Vec<_> = block.iter().map(lucene).collect();
                let vectors = docs.iter().map(|_| Vec::new()).collect();
                w.add_explicit_documents_with_vectors(None, docs, vectors)
                    .expect("adds");
            }
            w.commit().expect("commits");
        }
    }
    open_directory("published", dir, r#"{"properties":{}}"#, &[])
}

fn root<'a>(id: &'a str, seq_no: i64, source: &'a str) -> Doc<'a> {
    Doc {
        id,
        seq_no,
        version: seq_no.saturating_add(1),
        primary_term: Some(2),
        source: Some(source),
        routing: None,
    }
}

/// A nested child as stock's `SeqNoFieldMapper` and `VersionFieldMapper`
/// leave it: its root's `_id` term, sequence number and version, no
/// primary term and no `_source`.
fn child(id: &str, seq_no: i64) -> Doc<'_> {
    Doc {
        id,
        seq_no,
        version: seq_no.saturating_add(1),
        primary_term: None,
        source: None,
        routing: None,
    }
}

#[test]
fn a_root_is_found_with_its_meta_not_a_child_that_shares_its_id_and_sequence_number() {
    let shard = shard(&[&[
        &[child("a", 4), child("a", 4), root("a", 4, r#"{"n":1}"#)],
        &[root("b", 5, r#"{"n":2}"#)],
    ]]);
    assert_eq!(
        published_doc(&shard, "a").expect("reads"),
        Some(PublishedDoc {
            version: 5,
            seq_no: 4,
            primary_term: 2,
            source: br#"{"n":1}"#.to_vec(),
            routing: None,
        })
    );
    let b = published_doc(&shard, "b").expect("reads").expect("found");
    assert_eq!((b.seq_no, b.source), (5, br#"{"n":2}"#.to_vec()));
}

#[test]
fn a_custom_routing_is_read_back_with_the_source() {
    let routed = Doc {
        routing: Some("r7"),
        ..root("a", 0, "{}")
    };
    let shard = shard(&[&[&[routed]]]);
    let found = published_doc(&shard, "a").expect("reads").expect("found");
    assert_eq!(found.routing.as_deref(), Some("r7"));
}

#[test]
fn a_root_with_no_source_reads_as_none() {
    let bare = Doc {
        source: None,
        ..root("a", 0, "{}")
    };
    let shard = shard(&[&[&[bare]]]);
    assert_eq!(published_doc(&shard, "a").expect("reads"), None);
}

#[test]
fn an_id_no_root_carries_reads_as_none() {
    let shard = open(&Spec::new("published", 4));
    // The test index's documents carry `_id` and `_source` but no primary
    // term: no root, as a commit of nested children alone would be.
    assert_eq!(published_doc(&shard, &doc_id(1)).expect("reads"), None);
    assert_eq!(published_doc(&shard, "absent").expect("reads"), None);
}
