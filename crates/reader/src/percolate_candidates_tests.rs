//! docs/specs/query-percolate-extract AC-3: the candidates over stored
//! segments built in memory, against verifying every stored query.
//! Compiled only under `#[cfg(test)]`.

// ARITH: test arithmetic over small fixed counts.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::BTreeSet;

use lucene_analysis::Analyzer;
use lucene_search::multi_segment::OpenSegment;
use lucene_util::fixed_bit_set::FixedBitSet;
use oss_doc::mapping::Mapping as DocMapping;
use oss_format::WalRecord;

use super::candidates;
use crate::lucene_query::{QueryContext, to_lucene};
use crate::overlay::{Overlay, estimate_bytes};

/// The stored side: what a writer indexes for a percolator field `q`.
const STORED: &str = r#"{"properties":{"q":{"properties":{
    "extraction_result":{"type":"keyword"},
    "extracted_terms":{"type":"keyword"},
    "minimum_should_match_field":{"type":"long"}}}}}"#;

/// The documents' side.
const DOCS: &str = r#"{"properties":{"t":{"type":"text"},"k":{"type":"keyword"},
    "n":{"type":"long"},"o":{"type":"nested","properties":{"w":{"type":"keyword"}}}}}"#;

fn overlay(mapping: &str, sources: &[String]) -> Overlay {
    let mapping = DocMapping::from_descriptor(Some(mapping)).expect("mapping");
    let records: Vec<WalRecord<'_>> = sources
        .iter()
        .zip(0_i64..)
        .map(|(s, n)| WalRecord::index(n.to_string(), s.as_str(), n, 1, 1))
        .collect();
    let bytes = estimate_bytes(&records);
    Overlay::build_over_with(&mapping, &records, -1, bytes, &Default::default(), &[])
        .expect("builds")
}

/// One stored query's fields: its extraction results, its terms as
/// `(field, term)`, and its minimum, if any.
struct Stored<'a> {
    results: &'a [&'a str],
    terms: Vec<(String, String)>,
    msm: Option<i64>,
}

fn stored_source(s: &Stored<'_>) -> String {
    let list = |items: Vec<String>| items.join(",");
    let results = list(s.results.iter().map(|r| format!("\"{r}\"")).collect());
    let terms = list(
        s.terms
            .iter()
            .map(|(f, t)| format!("\"{f}\\u0000{t}\""))
            .collect(),
    );
    let msm = s
        .msm
        .map(|m| format!(",\"minimum_should_match_field\":{m}"))
        .unwrap_or_default();
    format!(r#"{{"q":{{"extraction_result":[{results}],"extracted_terms":[{terms}]{msm}}}}}"#)
}

/// The candidates among `stored` for the documents `docs`.
fn candidates_of(stored_mapping: &str, stored: &[String], docs: &[String]) -> Vec<i32> {
    candidates_deleting(stored_mapping, stored, &[], docs)
}

/// The candidates among `stored`, less those numbered `deleted`, for `docs`.
fn candidates_deleting(
    stored_mapping: &str,
    stored: &[String],
    deleted: &[i64],
    docs: &[String],
) -> Vec<i32> {
    let mut found = candidates_over(&[(stored_mapping, stored, deleted)], docs);
    found.remove(0)
}

/// One stored segment: its mapping, its stored queries and those deleted.
type Part<'a> = (&'a str, &'a [String], &'a [i64]);

/// The candidates of each of `parts`, one stored segment each, laid out
/// one after another as a shard's segments are, for the documents `docs`.
fn candidates_over(parts: &[Part<'_>], docs: &[String]) -> Vec<Vec<i32>> {
    let overlays: Vec<Overlay> = parts.iter().map(|(m, s, _)| overlay(m, s)).collect();
    let readers: Vec<_> = overlays
        .iter()
        .map(|o| o.reader().expect("a stored segment"))
        .collect();
    let opened: Vec<_> = readers
        .iter()
        .map(|r| r.open_segments().expect("opens"))
        .collect();
    let open: Vec<_> = opened.iter().map(|o| o.as_open_segments()).collect();
    // Each segment's live documents, and its reader at its base.
    let mut lives = Vec::new();
    let mut shard_readers = Vec::new();
    let mut base = 0;
    for ((_, _, deleted), reader) in parts.iter().zip(&readers) {
        let mut own = reader.segment_readers()[0].clone();
        own.doc_base = base;
        let max = usize::try_from(own.max_doc).expect("small");
        let mut live = FixedBitSet::new(max);
        (0..max).for_each(|d| live.set(d));
        deleted
            .iter()
            .for_each(|d| live.clear(usize::try_from(*d).expect("small")));
        lives.push(live);
        base += own.max_doc;
        shard_readers.push(own);
    }
    let segments: Vec<OpenSegment<'_>> = open
        .iter()
        .zip(parts)
        .zip(&lives)
        .zip(&shard_readers)
        .map(|(((open, (_, _, deleted)), live), reader)| {
            let [segment] = open.as_slice() else {
                panic!("one stored segment");
            };
            OpenSegment {
                fields: segment.fields,
                doc_in: segment.doc_in,
                pos_in: segment.pos_in,
                pay_in: segment.pay_in,
                live_docs: if deleted.is_empty() {
                    segment.live_docs
                } else {
                    Some(live)
                },
                doc_base: reader.doc_base,
                max_doc: segment.max_doc,
                cache: segment.cache,
                points: segment.points,
                reader: segment.reader,
                index_sort_prefix: segment.index_sort_prefix,
                termless: segment.termless,
                similarity: segment.similarity,
            }
        })
        .collect();
    let given = overlay(DOCS, docs);
    let given_reader = given.reader().expect("a document segment");
    let given_open = given_reader.open_segments().expect("opens");
    let given_open = given_open.as_open_segments();
    let found = candidates(
        &segments,
        &shard_readers,
        "q",
        given_open.first().expect("one segment").fields,
    )
    .expect("candidates");
    assert_eq!(found.len(), parts.len(), "a list a segment");
    found
}

fn t(f: &str, v: &str) -> (String, String) {
    (f.to_owned(), v.to_owned())
}

#[test]
fn the_count_must_reach_each_stored_query_s_minimum() {
    let stored = [
        // 0: one term the document holds.
        Stored {
            results: &["complete"],
            terms: vec![t("t", "brown")],
            msm: Some(1),
        },
        // 1: two terms, the document holds one.
        Stored {
            results: &["complete"],
            terms: vec![t("t", "fox"), t("t", "dog")],
            msm: Some(2),
        },
        // 2: only `failed`.
        Stored {
            results: &["failed"],
            terms: vec![],
            msm: None,
        },
        // 3: two terms reached across fields.
        Stored {
            results: &["partial"],
            terms: vec![t("k", "red"), t("t", "brown")],
            msm: Some(2),
        },
        // 4: a term the document holds, but no minimum.
        Stored {
            results: &["partial"],
            terms: vec![t("t", "brown")],
            msm: None,
        },
        // 5: a term the document lacks.
        Stored {
            results: &["complete"],
            terms: vec![t("t", "zzz")],
            msm: Some(1),
        },
        // 6: a minimum of 0 still needs one term.
        Stored {
            results: &["complete"],
            terms: vec![t("t", "brown")],
            msm: Some(0),
        },
        // 7: match-none: no terms, never a candidate.
        Stored {
            results: &["complete"],
            terms: vec![],
            msm: Some(0),
        },
    ];
    let stored: Vec<String> = stored.iter().map(stored_source).collect();
    let doc = [r#"{"t":"the brown fox","k":"red"}"#.to_owned()];
    assert_eq!(candidates_of(STORED, &stored, &doc), [0, 2, 3, 6]);
    // Several documents: the union of their terms; here the match is in
    // the second.
    let two = [
        r#"{"t":"nothing"}"#.to_owned(),
        r#"{"t":"fox dog"}"#.to_owned(),
    ];
    assert_eq!(candidates_of(STORED, &stored, &two), [1, 2]);
    // A deleted stored query is no candidate, whatever its terms.
    assert_eq!(candidates_deleting(STORED, &stored, &[0, 2], &doc), [3, 6]);
    // An empty document: `failed` alone.
    assert_eq!(candidates_of(STORED, &stored, &["{}".to_owned()]), [2]);
    // A nested document's terms count.
    let nested = [Stored {
        results: &["complete"],
        terms: vec![t("o.w", "x")],
        msm: Some(1),
    }];
    let nested: Vec<String> = nested.iter().map(stored_source).collect();
    let doc = [r#"{"o":[{"w":"x"}]}"#.to_owned()];
    assert_eq!(candidates_of(STORED, &nested, &doc), [0]);
}

#[test]
fn any_number_of_document_terms_keeps_the_minimum() {
    for n in [1_023, 1_024] {
        let words: Vec<String> = (0..n).map(|i| format!("w{i}")).collect();
        let last = format!("w{}", n - 1);
        let stored = [
            Stored {
                results: &["complete"],
                terms: vec![t("t", "w0"), t("t", &last)],
                msm: Some(2),
            },
            Stored {
                results: &["complete"],
                terms: vec![t("t", "w0"), t("t", "absent")],
                msm: Some(2),
            },
            Stored {
                results: &["complete"],
                terms: vec![t("t", &last)],
                msm: Some(1),
            },
        ];
        let stored: Vec<String> = stored.iter().map(stored_source).collect();
        let doc = [format!(r#"{{"t":"{}"}}"#, words.join(" "))];
        assert_eq!(candidates_of(STORED, &stored, &doc), [0, 2], "{n} terms");
    }
}

#[test]
fn each_segment_of_a_shard_has_its_own_candidates() {
    let one = |terms: Vec<(String, String)>, msm: i64| {
        stored_source(&Stored {
            results: &["complete"],
            terms,
            msm: Some(msm),
        })
    };
    let counting: Vec<String> = vec![
        one(vec![t("t", "zzz")], 1),
        one(vec![t("t", "brown")], 1),
        stored_source(&Stored {
            results: &["failed"],
            terms: vec![],
            msm: None,
        }),
    ];
    let ranged = r#"{"properties":{"q":{"properties":{
        "extraction_result":{"type":"keyword"},
        "extracted_terms":{"type":"keyword"},
        "minimum_should_match_field":{"type":"long"},
        "range_field":{"type":"keyword"}}}}}"#;
    let range: Vec<String> = vec![
        one(vec![t("t", "zzz")], 1).replacen("{\"q\":{", "{\"q\":{\"range_field\":\"r\",", 1),
        one(vec![t("t", "zzz")], 1),
    ];
    let later: Vec<String> = vec![
        one(vec![t("t", "brown")], 1),
        one(vec![t("t", "brown"), t("t", "fox")], 2),
        one(vec![t("t", "dog")], 1),
    ];
    let doc = [r#"{"t":"brown fox"}"#.to_owned()];
    let found = candidates_over(
        &[
            (STORED, &counting, &[]),
            (ranged, &range, &[]),
            (STORED, &later, &[0]),
        ],
        &doc,
    );
    assert_eq!(found, [vec![1, 2], vec![0, 1], vec![1]]);
}

#[test]
fn every_term_of_every_batch_counts() {
    // One stored query a document term: a term lost at any batch's edge
    // loses its stored query. 1,100 terms fill more than one batch.
    let words: Vec<String> = (0..1_100).map(|i| format!("w{i}")).collect();
    let stored: Vec<String> = words
        .iter()
        .map(|w| {
            stored_source(&Stored {
                results: &["complete"],
                terms: vec![t("t", w)],
                msm: Some(1),
            })
        })
        .collect();
    let doc = [format!(r#"{{"t":"{}"}}"#, words.join(" "))];
    let all: Vec<i32> = (0..1_100).collect();
    assert_eq!(candidates_of(STORED, &stored, &doc), all);
    // 400 terms of 200 bytes: more than one batch's bytes.
    let long: Vec<String> = (0..400).map(|i| format!("{i:0>200}")).collect();
    let stored: Vec<String> = long
        .iter()
        .map(|w| {
            stored_source(&Stored {
                results: &["complete"],
                terms: vec![t("t", w)],
                msm: Some(1),
            })
        })
        .collect();
    let doc = [format!(r#"{{"t":"{}"}}"#, long.join(" "))];
    let all: Vec<i32> = (0..400).collect();
    assert_eq!(candidates_of(STORED, &stored, &doc), all);
}

#[test]
fn batches_split_by_bytes_keep_every_term() {
    // 400 terms of 200 bytes: more than one batch's bytes.
    let words: Vec<String> = (0..400).map(|i| format!("{i:0>200}")).collect();
    let first = words[0].clone();
    let last = words[399].clone();
    let stored = [
        Stored {
            results: &["complete"],
            terms: vec![t("t", &first), t("t", &last)],
            msm: Some(2),
        },
        Stored {
            results: &["complete"],
            terms: vec![t("t", &last), t("t", "absent")],
            msm: Some(2),
        },
    ];
    let stored: Vec<String> = stored.iter().map(stored_source).collect();
    let doc = [format!(r#"{{"t":"{}"}}"#, words.join(" "))];
    assert_eq!(candidates_of(STORED, &stored, &doc), [0]);
}

#[test]
fn a_java_range_field_or_no_extracted_terms_falls_back() {
    let stored = [
        Stored {
            results: &["complete"],
            terms: vec![t("t", "zzz")],
            msm: Some(1),
        },
        Stored {
            results: &["failed"],
            terms: vec![],
            msm: None,
        },
    ];
    let sources: Vec<String> = stored.iter().map(stored_source).collect();
    let doc = [r#"{"t":"brown"}"#.to_owned()];
    // A segment a Java writer wrote with range extractions: every live one.
    let ranged = r#"{"properties":{"q":{"properties":{
        "extraction_result":{"type":"keyword"},
        "extracted_terms":{"type":"keyword"},
        "minimum_should_match_field":{"type":"long"},
        "range_field":{"type":"keyword"}}}}}"#;
    let mut with_range = sources.clone();
    with_range[0] = with_range[0].replacen("{\"q\":{", "{\"q\":{\"range_field\":\"r\",", 1);
    assert_eq!(candidates_of(ranged, &with_range, &doc), [0, 1]);
    assert_eq!(candidates_deleting(ranged, &with_range, &[0], &doc), [1]);
    // A segment without extracted terms: `failed` alone.
    let bare = r#"{"properties":{"q":{"properties":{"extraction_result":{"type":"keyword"}}}}}"#;
    let failed_only: Vec<String> = [
        r#"{"q":{"extraction_result":"complete"}}"#,
        r#"{"q":{"extraction_result":"failed"}}"#,
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    assert_eq!(candidates_of(bare, &failed_only, &doc), [1]);
}

#[path = "percolate_duel_tests.rs"]
mod duel;

/// The fields part C writes for a stored query, from its analysis.
fn written(query: &str) -> String {
    let mapping = crate::mapping::Mapping::from_json(DOCS).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let volatile = std::sync::atomic::AtomicBool::new(false);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: None,
        now_millis: Some(1_700_000_000_000),
        shard: None,
        volatile: Some(&volatile),
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let parsed = crate::percolate::parse_stored(query).expect("parses");
    let built = to_lucene(&parsed, &cx).expect("builds");
    let a = crate::percolate_analyze::analyze_built(
        &built,
        volatile.load(std::sync::atomic::Ordering::Relaxed),
    );
    let results: Vec<&str> = if a.unknown {
        vec!["failed"]
    } else if a.match_all {
        if a.verified {
            vec!["failed", "complete"]
        } else {
            vec!["failed"]
        }
    } else if a.verified {
        vec!["complete"]
    } else {
        vec!["partial"]
    };
    let terms = if a.unknown {
        vec![]
    } else {
        a.terms
            .iter()
            .map(|(f, v)| (f.clone(), String::from_utf8(v.clone()).expect("utf-8")))
            .collect()
    };
    let msm = (!a.unknown).then(|| i64::try_from(a.msm).expect("small"));
    stored_source(&Stored {
        results: &results,
        terms,
        msm,
    })
}

/// The stored queries that match one of `docs`, verifying every one.
fn verified(queries: &[String], docs: &[String]) -> BTreeSet<i32> {
    let given = overlay(DOCS, docs);
    let mapping = crate::mapping::Mapping::from_json(DOCS).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: given.doc_count(),
        knn: None,
        pinned: None,
        now_millis: Some(1_700_000_000_000),
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let mut out = BTreeSet::new();
    for (i, q) in (0_i32..).zip(queries) {
        let parsed = crate::percolate::parse_stored(q).expect("parses");
        let built = to_lucene(&parsed, &cx).expect("builds");
        if crate::percolate::best_score(&given, built, &mapping)
            .expect("runs")
            .is_some()
        {
            out.insert(i);
        }
    }
    out
}
