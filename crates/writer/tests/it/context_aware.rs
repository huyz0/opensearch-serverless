//! docs/specs/context-aware-segments: a shard of an index with
//! `index.context_aware.enabled` keeps each segment to one partition, the
//! value of the grouping field, and records it as stock's context-aware
//! segments do.

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::{self, LuceneVersion};
use lucene_index::segment_infos;
use lucene_store::{ByteBuffersDirectory, Directory};
use oss_format::WalRecord;
use oss_writer::index::ReplayWal;
use std::collections::BTreeMap;
use std::sync::Arc;

use oss_writer::index::{
    Expect, GroupingScript, GroupingValue, MergeGate, MergeGuard, MergeSettings, Shard,
};
use oss_writer::mapping::Mapping;

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

const MAPPING: &[u8] = br#"{"properties":{"tenant":{"type":"keyword"},"n":{"type":"integer"}}}"#;

fn shard<'d>(dir: &'d ByteBuffersDirectory, grouping: Option<&str>) -> Shard<'d> {
    let mut w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(MAPPING).expect("mapping");
    let s = Shard::new(dir, w, mapping, 1, Box::new(|| 0)).expect("shard");
    match grouping {
        Some(field) => s.with_context_aware(Some(field), 128),
        None => s,
    }
}

/// The `bucket` attribute of each committed segment, in commit order.
fn buckets(dir: &ByteBuffersDirectory) -> Vec<Option<String>> {
    let infos = segment_infos::read_latest(dir).expect("commit");
    infos
        .segments
        .iter()
        .map(|sci| {
            let file = dir
                .open(&format!("{}.si", sci.segment_name))
                .expect("segment info");
            let si = segment_info::parse(&file, &sci.segment_id).expect("parse");
            si.attributes
                .iter()
                .find(|(k, _)| k == "bucket")
                .map(|(_, v)| v.clone())
        })
        .collect()
}

fn write(s: &mut Shard<'_>, id: &str, tenant: &str) {
    let source = format!(r#"{{"tenant":"{tenant}","n":1}}"#);
    s.index(id, source.as_bytes(), false, &Expect::default())
        .expect("indexed");
}

// AC-2: runs of one tenant share a segment, each recording its partition.
#[test]
fn a_context_aware_shard_flushes_one_partition_a_segment() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir, Some("tenant"));
    for (i, t) in ["a", "a", "b", "b", "a"].into_iter().enumerate() {
        write(&mut s, &format!("d{i}"), t);
    }
    s.refresh().expect("refresh");
    let mut seen = buckets(&dir);
    seen.sort();
    assert_eq!(seen, [Some("a".into()), Some("b".into())]);
}

// AC-4: a document without the grouping field takes the default partition.
#[test]
fn a_document_without_the_grouping_field_takes_the_default_partition() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir, Some("tenant"));
    s.index("d0", br#"{"n":1}"#, false, &Expect::default())
        .expect("indexed");
    s.refresh().expect("refresh");
    assert_eq!(buckets(&dir), [Some("-2".into())]);
}

// AC-4: enabled with no grouping field, every document takes the default.
#[test]
fn enabled_without_a_grouping_field_every_document_takes_the_default_partition() {
    let dir = ByteBuffersDirectory::new();
    let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(MAPPING).expect("mapping");
    let mut s = Shard::new(&dir, w, mapping, 1, Box::new(|| 0))
        .expect("shard")
        .with_context_aware(None, 128);
    for (i, t) in ["a", "b", "a"].into_iter().enumerate() {
        write(&mut s, &format!("d{i}"), t);
    }
    s.refresh().expect("refresh");
    assert_eq!(buckets(&dir), [Some("-2".into())]);
}

// AC-6: the setting off records nothing and keeps one segment.
#[test]
fn a_shard_without_context_aware_records_no_partition() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir, None);
    for (i, t) in ["a", "b", "a"].into_iter().enumerate() {
        write(&mut s, &format!("d{i}"), t);
    }
    s.refresh().expect("refresh");
    assert_eq!(buckets(&dir), [None]);
}

/// Live documents of the latest commit: each segment's `maxDoc` less its
/// deletes.
fn live(dir: &ByteBuffersDirectory) -> i32 {
    let infos = segment_infos::read_latest(dir).expect("commit");
    infos
        .segments
        .iter()
        .map(|sci| {
            let file = dir
                .open(&format!("{}.si", sci.segment_name))
                .expect("segment info");
            let si = segment_info::parse(&file, &sci.segment_id).expect("parse");
            si.doc_count
                .saturating_sub(sci.del_count)
                .saturating_sub(sci.soft_del_count)
        })
        .sum()
}

// AC-11: a document re-indexed under another tenant replaces the first, whose
// segment is in another partition.
#[test]
fn a_document_moved_to_another_partition_replaces_the_first() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir, Some("tenant"));
    write(&mut s, "d0", "a");
    write(&mut s, "d1", "b");
    write(&mut s, "d0", "b");
    s.refresh().expect("refresh");
    let mut seen = buckets(&dir);
    seen.sort();
    assert_eq!(seen, [Some("a".into()), Some("b".into())]);
    assert_eq!(live(&dir), 2);
}

// AC-4: a delete's tombstone takes the default partition, and the document
// in the other partition is gone.
#[test]
fn a_delete_takes_the_default_partition_and_removes_the_document() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir, Some("tenant"));
    write(&mut s, "d0", "a");
    write(&mut s, "d1", "b");
    s.delete("d0", &Expect::default()).expect("deleted");
    s.refresh().expect("refresh");
    let mut seen = buckets(&dir);
    seen.sort();
    assert_eq!(
        seen,
        [Some("-2".into()), Some("a".into()), Some("b".into())]
    );
}

// AC-7: a partition past the bound is refused, the buffered documents are
// untouched, and the next refresh lets it in.
#[test]
fn a_partition_past_the_bound_is_refused_until_the_next_refresh() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir, Some("tenant")).with_context_aware(Some("tenant"), 2);
    write(&mut s, "d0", "a");
    write(&mut s, "d1", "b");
    write(&mut s, "d2", "a");
    let refused = s
        .index("d3", br#"{"tenant":"c","n":1}"#, false, &Expect::default())
        .expect_err("a third partition is refused");
    match refused {
        oss_writer::index::Refused::Mapping(e) => {
            assert_eq!(e.ty, "circuit_breaking_exception");
            assert!(e.reason.contains("max_partitions"));
        }
        other => panic!("{other:?}"),
    }
    s.refresh().expect("refresh");
    assert_eq!(live(&dir), 3);
    write(&mut s, "d3", "c");
    s.refresh().expect("refresh");
    assert_eq!(live(&dir), 4);
}

// A replayed write was accepted once: the bound never refuses it.
#[test]
fn replay_takes_more_partitions_than_the_bound_without_a_refresh() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir, Some("tenant")).with_context_aware(Some("tenant"), 2);
    for (seq, t) in ["a", "b", "c"].into_iter().enumerate() {
        let seq = i64::try_from(seq).expect("small");
        let record = WalRecord::index(
            format!("d{seq}"),
            format!(r#"{{"tenant":"{t}","n":1}}"#),
            seq,
            1,
            1,
        );
        s.replay(&record).expect("replays");
    }
    s.refresh().expect("refresh");
    assert_eq!(buckets(&dir).len(), 3);
    assert_eq!(live(&dir), 3);
}

// AC-11: the old version sits in a segment already flushed in another
// partition, and the update and the delete still reach it.
#[test]
fn an_update_and_a_delete_reach_a_segment_flushed_in_another_partition() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir, Some("tenant"));
    write(&mut s, "d0", "a");
    write(&mut s, "d1", "a");
    s.refresh().expect("refresh");
    write(&mut s, "d0", "b");
    s.delete("d1", &Expect::default()).expect("deleted");
    s.refresh().expect("refresh");
    // Only d0, now in b, is live: d1 is gone, and a tombstone counts as soft-deleted.
    assert_eq!(live(&dir), 1);
    let mut seen = buckets(&dir);
    seen.sort();
    assert!(seen.contains(&Some("a".into())) && seen.contains(&Some("b".into())));
}

/// A script that names the partition `<value>-s` and refuses the value `bad`.
struct Suffix;

impl GroupingScript for Suffix {
    fn bucket(&self, _field: &str, value: &GroupingValue) -> Result<String, String> {
        match value {
            GroupingValue::Str(s) if s == "bad" => Err("bad value".into()),
            GroupingValue::Str(s) if s == "long" => Ok("x".repeat(300)),
            GroupingValue::Str(s) => Ok(format!("{s}-s")),
            _ => Err("not a string".into()),
        }
    }
}

fn scripted<'d>(dir: &'d ByteBuffersDirectory) -> Shard<'d> {
    shard(dir, Some("tenant")).with_grouping_script(Arc::new(Suffix))
}

// AC-13: the script names the partition, not the field's text.
#[test]
fn a_grouping_script_names_the_partition() {
    let dir = ByteBuffersDirectory::new();
    let mut s = scripted(&dir);
    for (i, t) in ["a", "a", "b"].into_iter().enumerate() {
        write(&mut s, &format!("d{i}"), t);
    }
    s.refresh().expect("refresh");
    let mut seen = buckets(&dir);
    seen.sort();
    assert_eq!(seen, [Some("a-s".into()), Some("b-s".into())]);
}

// AC-13: a script that fails or names too long a partition refuses a live
// write as a 400 script_exception, and the document is not indexed.
#[test]
fn a_script_failure_refuses_the_write() {
    let dir = ByteBuffersDirectory::new();
    let mut s = scripted(&dir);
    for tenant in ["bad", "long"] {
        let source = format!(r#"{{"tenant":"{tenant}","n":1}}"#);
        let err = s
            .index("d0", source.as_bytes(), false, &Expect::default())
            .expect_err("refused");
        assert!(format!("{err:?}").contains("script_exception"), "{err:?}");
    }
    s.refresh().expect("refresh");
    assert_eq!(live(&dir), 0);
}

// AC-13: replay names the partition again with the script, and a failure
// there takes the default partition rather than stop a takeover.
#[test]
fn replay_names_partitions_with_the_script_and_never_fails() {
    let dir = ByteBuffersDirectory::new();
    let mut s = scripted(&dir);
    for (seq, t) in ["a", "bad"].into_iter().enumerate() {
        let seq = i64::try_from(seq).expect("small");
        let record = WalRecord::index(
            format!("d{seq}"),
            format!(r#"{{"tenant":"{t}","n":1}}"#),
            seq,
            1,
            1,
        );
        s.replay(&record).expect("replays");
    }
    s.refresh().expect("refresh");
    let mut seen = buckets(&dir);
    seen.sort();
    assert_eq!(seen, [Some("-2".into()), Some("a-s".into())]);
    assert_eq!(live(&dir), 2);
}

/// A gate that lets every merge start.
struct Open;

impl MergeGate for Open {
    fn try_start(&self, _: u64) -> Option<Box<dyn MergeGuard>> {
        Some(Box::new(()))
    }
}

fn merging(s: Shard<'_>) -> Shard<'_> {
    s.with_merging(
        MergeSettings {
            segments_per_tier: 2,
            max_merge_at_once: 4,
            max_merged_segment_bytes: 64 << 20,
        },
        Arc::new(Open),
    )
}

/// Writes `rounds` refreshes, each with one document of tenant `a` and one of `b`.
fn rounds(s: &mut Shard<'_>, from: usize, rounds: usize) {
    for r in from..from.saturating_add(rounds) {
        write(s, &format!("a{r}"), "a");
        write(s, &format!("b{r}"), "b");
        s.refresh().expect("refresh");
    }
}

// AC-3: the natural merge policy only ever merges segments of one partition,
// and still merges them.
#[test]
fn a_merge_never_joins_two_partitions() {
    let dir = ByteBuffersDirectory::new();
    let mut s = merging(shard(&dir, Some("tenant")));
    rounds(&mut s, 0, 8);
    let seen = buckets(&dir);
    assert!(
        seen.iter().all(Option::is_some),
        "every segment names one partition: {seen:?}"
    );
    assert!(
        seen.len() < 16,
        "the policy merged: {} segments",
        seen.len()
    );
    assert_eq!(live(&dir), 16);
    let by: BTreeMap<_, usize> = seen.iter().fold(BTreeMap::new(), |mut m, b| {
        *m.entry(b.clone()).or_default() += 1;
        m
    });
    assert_eq!(by.len(), 2, "two partitions only: {by:?}");
}

// AC-10: a shard reopened over the published segments keeps merging per
// partition, reading each segment's partition from its `.si`.
#[test]
fn a_reopened_shard_keeps_merging_per_partition() {
    let dir = ByteBuffersDirectory::new();
    {
        let mut s = shard(&dir, Some("tenant"));
        rounds(&mut s, 0, 3);
    }
    let before = buckets(&dir);
    assert_eq!(before.len(), 6);
    let mut s = merging(shard(&dir, Some("tenant")));
    rounds(&mut s, 3, 6);
    let seen = buckets(&dir);
    assert!(seen.iter().all(Option::is_some), "{seen:?}");
    assert!(seen.len() < 18, "the reopened shard merged: {}", seen.len());
    assert_eq!(live(&dir), 18);
}

// AC-12: alternating small bulks (no refresh between) still give one segment
// per partition at the refresh, and a refresh after each round gives at most
// one segment per partition per refresh.
#[test]
fn alternating_small_bulks_give_one_segment_a_partition_a_refresh() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir, Some("tenant"));
    for r in 0..4 {
        write(&mut s, &format!("a{r}"), "a");
        write(&mut s, &format!("b{r}"), "b");
    }
    s.refresh().expect("refresh");
    assert_eq!(buckets(&dir).len(), 2);
    let before = buckets(&dir).len();
    for r in 4..7 {
        write(&mut s, &format!("a{r}"), "a");
        write(&mut s, &format!("b{r}"), "b");
        s.refresh().expect("refresh");
        assert!(buckets(&dir).len() <= before + 2 * (r - 3));
    }
    assert_eq!(buckets(&dir).len(), before + 6);
}

// AC-6: a shard with the setting off writes the same files, of the same
// sizes, as a context-aware shard whose documents all take the default
// partition: the setting changes the segment's attributes and nothing else.
// (Segment ids differ run to run, so file bytes are compared by extension
// and length, not content.)
#[test]
fn the_setting_changes_attributes_and_not_the_data_files() {
    fn sizes(dir: &ByteBuffersDirectory) -> BTreeMap<String, u64> {
        let infos = segment_infos::read_latest(dir).expect("commit");
        let mut out = BTreeMap::new();
        for sci in &infos.segments {
            for name in dir.list_all().expect("list") {
                if name.starts_with(&sci.segment_name)
                    && !name.ends_with(".si")
                    && !name.ends_with(".fnm")
                {
                    let ext = name.rsplit('.').next().unwrap_or_default().to_owned();
                    *out.entry(ext).or_default() += dir.file_length(&name).expect("length");
                }
            }
        }
        out
    }
    let off_dir = ByteBuffersDirectory::new();
    let on_dir = ByteBuffersDirectory::new();
    let mut off = shard(&off_dir, None);
    let mut on = shard(&on_dir, None).with_context_aware(None, 128);
    for s in [&mut off, &mut on] {
        for i in 0..20 {
            write(s, &format!("d{i}"), "a");
        }
        s.refresh().expect("refresh");
    }
    assert_eq!(buckets(&off_dir), [None]);
    assert_eq!(buckets(&on_dir), [Some("-2".into())]);
    assert_eq!(sizes(&off_dir), sizes(&on_dir));
}

// The native ANN flush admission reads `indexing_buffer_bytes`: a partition
// parked behind another is still counted, so the admission never sees the
// buffer shrink while documents wait.
#[test]
fn a_parked_partitions_documents_count_toward_the_indexing_buffer() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir, Some("tenant"));
    for i in 0..200 {
        write(&mut s, &format!("a{i}"), "a");
    }
    let one = s.indexing_buffer_bytes();
    write(&mut s, "b0", "b");
    assert!(
        s.indexing_buffer_bytes() >= one,
        "parking must not drop the count"
    );
    for i in 0..200 {
        write(&mut s, &format!("b{i}"), "b");
    }
    assert!(s.indexing_buffer_bytes() > one);
}
