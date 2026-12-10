//! docs/specs/node-reindex: `POST /_reindex` between two indexes of a writer
//! node, with the search half faked.

// ARITH: offsets into a reply are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use super::by_query_rig::{Rig, call, put, rig, rig_reindex, source_of};
use crate::support;
use oss_blob::BlobStore as _;
use oss_coordinator::docs::by_query::Hit;
use oss_node::by_query::ReindexSettings;

fn reindex_body(extra: &str) -> String {
    format!(
        r#"{{"source":{{"index":"docs","query":{{"match":{{"n":1}}}}}},"dest":{{"index":"dest"{extra}}}}}"#
    )
}

/// `body` without its closing brace, ready for a `"script"` member.
fn with_script(body: &str) -> String {
    body.strip_suffix('}').expect("an object").to_owned()
}

fn dest_of(r: &Rig, id: &str) -> String {
    call(r, "GET", &format!("/dest/_doc/{id}"), None).text()
}

// docs/specs/node-reindex AC-1
#[test]
fn matching_documents_are_copied_to_the_destination() {
    for bulk_docs in [1, 500] {
        matching_documents_are_copied_to_the_destination_at(bulk_docs);
    }
}

fn matching_documents_are_copied_to_the_destination_at(bulk_docs: usize) {
    let r = rig_reindex(
        ReindexSettings {
            bulk_docs,
            ..ReindexSettings::default()
        },
        None,
    );
    let hits: Vec<Hit> = ["a", "b"].iter().map(|id| put(&r, id)).collect();
    put(&r, "keep");
    *r.matches.hits.lock().unwrap() = hits;
    let reply = call(&r, "POST", "/_reindex", Some(&reindex_body("")));
    let text = reply.text();
    assert_eq!(reply.status, 200, "{text}");
    assert!(
        text.contains(r#""total":2,"updated":0,"created":2"#),
        "{text}"
    );
    assert!(dest_of(&r, "a").contains(r#""n":1"#));
    assert!(dest_of(&r, "b").contains(r#""found":true"#));
    assert!(dest_of(&r, "keep").contains(r#""found":false"#));
    assert!(
        source_of(&r, "a").contains(r#""found":true"#),
        "source stays"
    );
}

// docs/specs/node-reindex AC-2
#[test]
fn a_script_edits_skips_or_deletes_in_the_destination() {
    for bulk_docs in [1, 500] {
        a_script_edits_skips_or_deletes_in_the_destination_at(bulk_docs);
    }
}

fn a_script_edits_skips_or_deletes_in_the_destination_at(bulk_docs: usize) {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let r = rig_reindex(
        ReindexSettings {
            bulk_docs,
            ..ReindexSettings::default()
        },
        None,
    );
    let hits: Vec<Hit> = ["a", "b", "c"].iter().map(|id| put(&r, id)).collect();
    *r.matches.hits.lock().unwrap() = hits;
    // `a` exists in the destination, so the script's delete has something to remove.
    call(&r, "PUT", "/dest/_doc/a", Some(r#"{"n":9}"#));
    let script = r#","script":{"source":"if (ctx._id == 'a') { ctx.op = 'delete' } else if (ctx._id == 'b') { ctx.op = 'noop' } else { ctx._source.n += params.by }","params":{"by":4}}"#;
    let body = with_script(&reindex_body("")) + script + "}";
    let reply = call(&r, "POST", "/_reindex", Some(&body));
    let text = reply.text();
    assert_eq!(reply.status, 200, "{text}");
    assert!(
        text.contains(r#""total":3"#) && text.contains(r#""created":1"#),
        "{text}"
    );
    assert!(
        text.contains(r#""deleted":1"#) && text.contains(r#""noops":1"#),
        "{text}"
    );
    assert!(dest_of(&r, "a").contains(r#""found":false"#));
    assert!(dest_of(&r, "b").contains(r#""found":false"#));
    assert!(dest_of(&r, "c").contains(r#""n":5"#));
    oss_reader::painless_switch::set_native_compile(false);
}

// docs/specs/node-reindex AC-3
#[test]
fn op_type_create_conflicts_on_an_existing_document_and_index_overwrites() {
    for bulk_docs in [1, 500] {
        op_type_create_conflicts_on_an_existing_document_and_index_overwrites_at(bulk_docs);
    }
}

fn op_type_create_conflicts_on_an_existing_document_and_index_overwrites_at(bulk_docs: usize) {
    for (extra, query, status, created, updated, conflicts) in [
        (r#","op_type":"create""#, "", 409, 0, 0, 1),
        (r#","op_type":"create""#, "?conflicts=proceed", 200, 1, 0, 1),
        ("", "", 200, 1, 1, 0),
    ] {
        let r = rig_reindex(
            ReindexSettings {
                bulk_docs,
                ..ReindexSettings::default()
            },
            None,
        );
        let hits: Vec<Hit> = ["a", "b"].iter().map(|id| put(&r, id)).collect();
        *r.matches.hits.lock().unwrap() = hits;
        call(&r, "PUT", "/dest/_doc/a", Some(r#"{"n":9}"#));
        let reply = call(
            &r,
            "POST",
            &format!("/_reindex{query}"),
            Some(&reindex_body(extra)),
        );
        let text = reply.text();
        assert_eq!(reply.status, status, "{extra}{query}: {text}");
        assert!(
            text.contains(&format!(r#""version_conflicts":{conflicts}"#)),
            "{text}"
        );
        if status == 200 {
            assert!(text.contains(&format!(r#""created":{created}"#)), "{text}");
            assert!(text.contains(&format!(r#""updated":{updated}"#)), "{text}");
        } else {
            assert!(text.contains("version_conflict_engine_exception"), "{text}");
        }
        if extra.is_empty() {
            assert!(dest_of(&r, "a").contains(r#""n":1"#), "overwritten");
        }
    }
}

// docs/specs/node-reindex AC-4
#[test]
fn reindex_max_docs_bounds_the_copy() {
    let r = rig();
    let hits: Vec<Hit> = ["a", "b", "c"].iter().map(|id| put(&r, id)).collect();
    *r.matches.hits.lock().unwrap() = hits;
    let reply = call(&r, "POST", "/_reindex?max_docs=2", Some(&reindex_body("")));
    assert!(reply.text().contains(r#""created":2"#), "{}", reply.text());
    assert!(dest_of(&r, "c").contains(r#""found":false"#));
}

// docs/specs/node-reindex AC-5
#[test]
fn a_reindex_this_node_cannot_serve_is_refused() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(false);
    let r = rig();
    let scripted = with_script(&reindex_body("")) + r#","script":{"source":"1"}}"#;
    let off = call(&r, "POST", "/_reindex", Some(&scripted));
    assert_eq!(off.status, 501, "{}", off.text());
    oss_reader::painless_switch::set_native_compile(true);
    let cases: Vec<(&str, String, u16, &str)> = vec![
        (
            "/_reindex",
            r#"{"source":{"index":"nope"},"dest":{"index":"dest"}}"#.into(),
            404,
            "index_not_found",
        ),
        (
            "/_reindex",
            r#"{"source":{"index":"docs"},"dest":{"index":"nope"}}"#.into(),
            404,
            "index_not_found",
        ),
        (
            "/_reindex",
            r#"{"source":{"index":"docs"},"dest":{"index":"docs"}}"#.into(),
            400,
            "cannot write into",
        ),
        (
            "/_reindex",
            r#"{"source":{"index":["docs","dest"]},"dest":{"index":"dest"}}"#.into(),
            400,
            "index",
        ),
        (
            "/_reindex",
            r#"{"source":{"index":"do*"},"dest":{"index":"dest"}}"#.into(),
            400,
            "index",
        ),
        (
            "/_reindex",
            r#"{"source":{"index":"docs","size":5},"dest":{"index":"dest"}}"#.into(),
            400,
            "size",
        ),
        (
            "/_reindex",
            r#"{"source":{"index":"docs"},"dest":{"index":"dest","pipeline":"p"}}"#.into(),
            400,
            "pipeline",
        ),
        (
            "/_reindex",
            r#"{"dest":{"index":"dest"}}"#.into(),
            400,
            "index",
        ),
        ("/_reindex", "[]".into(), 400, "object"),
        (
            "/_reindex?slices=0",
            reindex_body(""),
            400,
            "[slices] must be at least 1",
        ),
    ];
    for (target, body, status, word) in cases {
        let reply = call(&r, "POST", target, Some(&body));
        assert_eq!(reply.status, status, "{target} {body}: {}", reply.text());
        assert!(
            reply.text().contains(word),
            "{target} {body}: {}",
            reply.text()
        );
    }
    let hits = vec![put(&r, "a")];
    *r.matches.hits.lock().unwrap() = hits;
    for script in ["ctx._source.n = ", "ctx._source.n = ctx.nope.x"] {
        let body =
            with_script(&reindex_body("")) + &format!(r#","script":{{"source":"{script}"}}}}"#);
        let reply = call(&r, "POST", "/_reindex", Some(&body));
        assert_eq!(reply.status, 400, "{script}: {}", reply.text());
        assert!(
            reply.text().contains("script_exception"),
            "{}",
            reply.text()
        );
    }
    oss_reader::painless_switch::set_native_compile(false);
}

/// Copies `n` documents through a rig reading `settings`; the answer and the
/// log PUTs the copy made. With a `slot`, the limiter's one slot is held from
/// after the documents are written until the given time has passed (for
/// good with none).
fn copy_all(
    n: usize,
    settings: ReindexSettings,
    slot: Option<(
        oss_writer::admission::WriteLimiter,
        Option<std::time::Duration>,
    )>,
) -> (Rig, support::Reply, u64) {
    let r = rig_reindex(settings, slot.as_ref().map(|(l, _)| l.clone()));
    let hits: Vec<Hit> = (0..n).map(|i| put(&r, &format!("d{i}"))).collect();
    *r.matches.hits.lock().unwrap() = hits;
    let mut release = None;
    let mut kept = None;
    if let Some((limiter, after)) = slot {
        let held = limiter.admit(0).expect("the one slot");
        match after {
            Some(after) => {
                release = Some(std::thread::spawn(move || {
                    std::thread::sleep(after);
                    drop(held);
                }));
            }
            None => kept = Some(held),
        }
    }
    let before = r.store.meter().count(oss_blob::S3Op::Put);
    let reply = call(&r, "POST", "/_reindex", Some(&reindex_body("")));
    let puts = r.store.meter().count(oss_blob::S3Op::Put) - before;
    if let Some(release) = release {
        release.join().expect("ends");
    }
    drop(kept);
    (r, reply, puts)
}
// docs/specs/node-reindex AC-6
#[test]
fn hits_are_written_in_bulks_not_one_at_a_time() {
    let one = ReindexSettings {
        bulk_docs: 1,
        ..ReindexSettings::default()
    };
    let many = ReindexSettings {
        bulk_docs: 100,
        ..ReindexSettings::default()
    };
    let (_r, reply, single_puts) = copy_all(250, one, None);
    assert!(reply.text().contains(r#""total":250"#), "{}", reply.text());
    assert!(single_puts >= 250, "one write each: {single_puts} PUTs");
    let (r, reply, batched_puts) = copy_all(250, many, None);
    let text = reply.text();
    assert!(
        text.contains(r#""total":250,"updated":0,"created":250"#),
        "{text}"
    );
    assert!(
        batched_puts * 20 <= single_puts,
        "250 hits in bulks of 100 took {batched_puts} PUTs against {single_puts}"
    );
    for id in ["d0", "d99", "d100", "d249"] {
        assert!(dest_of(&r, id).contains(r#""found":true"#), "{id}");
    }
}

// docs/specs/node-reindex AC-7
#[test]
fn items_the_node_refuses_with_a_429_are_retried_and_counted() {
    // A limiter of one slot, held from outside while the copy starts: every
    // write is refused until the slot is given back.
    let limiter = oss_writer::admission::WriteLimiter::new(60_000, 600_000, 1, 1);
    let settings = ReindexSettings {
        bulk_docs: 50,
        max_retries: 11,
        backoff_millis: 20,
        max_slices: 8,
    };
    let after = Some(std::time::Duration::from_millis(300));
    let (r, reply, _) = copy_all(20, settings, Some((limiter, after)));
    let text = reply.text();
    assert_eq!(reply.status, 200, "{text}");
    assert!(
        text.contains(r#""total":20,"updated":0,"created":20"#),
        "{text}"
    );
    assert!(!text.contains(r#""retries":{"bulk":0"#), "retried: {text}");
    assert!(dest_of(&r, "d19").contains(r#""found":true"#));
}

// docs/specs/node-reindex AC-7
#[test]
fn with_no_retries_a_refusal_fails_the_reindex_with_its_429() {
    let limiter = oss_writer::admission::WriteLimiter::new(60_000, 600_000, 1, 1);
    let settings = ReindexSettings {
        bulk_docs: 50,
        max_retries: 0,
        backoff_millis: 20,
        max_slices: 8,
    };
    let (_r, reply, _) = copy_all(5, settings, Some((limiter, None)));
    assert_eq!(reply.status, 429, "{}", reply.text());
}

// docs/specs/node-reindex AC-6
#[test]
fn skipped_and_written_hits_stay_matched_across_bulk_boundaries() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    // 10 hits in bulks of 4; every third is a no-op and `d4` is deleted.
    let r = rig_reindex(
        ReindexSettings {
            bulk_docs: 4,
            ..ReindexSettings::default()
        },
        None,
    );
    let hits: Vec<Hit> = (0..10).map(|i| put(&r, &format!("d{i}"))).collect();
    *r.matches.hits.lock().unwrap() = hits;
    call(&r, "PUT", "/dest/_doc/d4", Some(r#"{"n":9}"#));
    let script = r#","script":{"source":"if (ctx._id == 'd0' || ctx._id == 'd3' || ctx._id == 'd6' || ctx._id == 'd9') { ctx.op = 'noop' } else if (ctx._id == 'd4') { ctx.op = 'delete' } else { ctx._source.n += 10 }"}"#;
    let body = with_script(&reindex_body("")) + script + "}";
    let reply = call(&r, "POST", "/_reindex", Some(&body));
    let text = reply.text();
    assert_eq!(reply.status, 200, "{text}");
    assert!(
        text.contains(r#""total":10"#)
            && text.contains(r#""created":5"#)
            && text.contains(r#""deleted":1"#)
            && text.contains(r#""noops":4"#),
        "{text}"
    );
    for id in ["d0", "d3", "d4", "d6", "d9"] {
        assert!(dest_of(&r, id).contains(r#""found":false"#), "{id} absent");
    }
    for id in ["d1", "d2", "d5", "d7", "d8"] {
        assert!(dest_of(&r, id).contains(r#""n":11"#), "{id} copied edited");
    }
    oss_reader::painless_switch::set_native_compile(false);
}

// docs/specs/node-reindex AC-6
#[test]
fn a_bulk_closes_once_its_documents_hold_four_mebibytes() {
    // Three documents: the second of the large ones fills a bulk, so the copy
    // takes two bulks where three small documents take one.
    let copy_puts = |pad: usize| {
        let r = rig_reindex(ReindexSettings::default(), None);
        let body = format!(r#"{{"n":1,"pad":"{}"}}"#, "x".repeat(pad));
        let hits: Vec<Hit> = (0..3)
            .map(|i| super::by_query_rig::put_body(&r, &format!("d{i}"), &body))
            .collect();
        *r.matches.hits.lock().unwrap() = hits;
        let before = r.store.meter().count(oss_blob::S3Op::Put);
        let reply = call(&r, "POST", "/_reindex", Some(&reindex_body("")));
        assert!(reply.text().contains(r#""total":3"#), "{}", reply.text());
        r.store.meter().count(oss_blob::S3Op::Put) - before
    };
    let small = copy_puts(10);
    let large = copy_puts(2_500_000);
    assert!(
        large > small,
        "2.5 MB documents took {large} PUTs, small ones {small}: no split by size"
    );
}
