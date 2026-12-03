//! The stored queries of a percolator segment that may match the given
//! documents: the documents Java's candidate query (`PercolatorFieldMapper.
//! createCandidateQuery`, modules/percolator, OpenSearch 3.10.0) matches,
//! found without building it.
//!
//! Java's query is a `CoveringQuery` with one term query per term of the
//! in-memory segment on `<field>.extracted_terms`, whose per-document
//! minimum is `<field>.minimum_should_match_field`, ORed with
//! `extraction_result:failed`. Here each document term's postings add one to
//! a count a stored query, and a stored query is a candidate when its count
//! reaches its minimum. Java falls back to a `TermInSetQuery` above the max
//! clause count, which drops the minimum; the count keeps it at any number
//! of terms.

use lucene_codecs::blocktree::BlockTreeFields;
use lucene_codecs::doc_values::{NumericEntry, numeric_value};
use lucene_search::directory_reader::SegmentReader;
use lucene_search::multi_segment::OpenSegment;
use lucene_search::{Clause, TermQuery};
use oss_doc::document::{EXTRACTION_COMPLETE, EXTRACTION_FAILED, extraction_result_field};

use crate::failure::Failure;

/// The bytes a stored query's count takes.
pub(crate) const BYTES_A_COUNT: usize = 4;

/// The count of a stored query that holds `failed`: a candidate whatever
/// its terms.
const FAILED: u32 = u32::MAX;

fn engine(e: impl std::fmt::Display) -> Failure {
    // ALLOC: error path; one message.
    Failure::plain("exception", e.to_string())
}

/// The field holding a stored query's extracted terms, as `f\0term`.
pub(crate) fn extracted_terms_field(field: &str) -> String {
    // ALLOC: one field name.
    format!("{field}.extracted_terms")
}

/// The field holding a stored query's minimum of extracted terms.
pub(crate) fn minimum_field(field: &str) -> String {
    // ALLOC: one field name.
    format!("{field}.minimum_should_match_field")
}

/// The field a Java writer puts a stored query's range extractions in.
pub(crate) fn range_field(field: &str) -> String {
    // ALLOC: one field name.
    format!("{field}.range_field")
}

/// Adds one to the count of each document collected; a document that holds
/// `failed` stays `FAILED`.
struct Counts<'c>(&'c mut [u32]);

impl lucene_search::collector::Collector for Counts<'_> {
    fn collect(&mut self, doc_id: i32) {
        if let Some(c) = usize::try_from(doc_id).ok().and_then(|d| self.0.get_mut(d)) {
            *c = c.saturating_add(1);
        }
    }
}

/// Marks each document collected as holding `failed`.
struct Failed<'c>(&'c mut [u32]);

impl lucene_search::collector::Collector for Failed<'_> {
    fn collect(&mut self, doc_id: i32) {
        if let Some(c) = usize::try_from(doc_id).ok().and_then(|d| self.0.get_mut(d)) {
            *c = FAILED;
        }
    }
}

/// Marks the candidates that also hold `complete` by negating them; both
/// the candidates and the collected documents ascend, so one cursor walks
/// both.
struct Complete<'c> {
    docs: &'c mut [i32],
    at: usize,
}

impl lucene_search::collector::Collector for Complete<'_> {
    fn collect(&mut self, doc_id: i32) {
        while self.docs.get(self.at).is_some_and(|d| *d < doc_id) {
            self.at = self.at.saturating_add(1);
        }
        if let Some(d) = self.docs.get_mut(self.at).filter(|d| **d == doc_id) {
            *d = !*d;
        }
    }
}

/// One segment's candidates: the first `verified` of `docs` match without
/// being verified, and the rest are to be verified; each part ascends.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Candidates {
    pub(crate) docs: Vec<i32>,
    pub(crate) verified: usize,
}

impl Candidates {
    /// The candidates to verify.
    pub(crate) fn to_verify(&self) -> &[i32] {
        self.docs.get(self.verified..).unwrap_or_default()
    }

    /// The candidates that match without verification.
    pub(crate) fn verified(&self) -> &[i32] {
        self.docs.get(..self.verified).unwrap_or_default()
    }
}

/// Splits ascending `docs` by the postings of `complete` in `segment`: the
/// candidates that hold it first, in place, so no list is added.
fn split(
    segment: &OpenSegment<'_>,
    complete: Option<&TermQuery>,
    mut docs: Vec<i32>,
) -> Result<Candidates, Failure> {
    let Some(complete) = complete.filter(|_| !docs.is_empty()) else {
        return Ok(Candidates { docs, verified: 0 });
    };
    lucene_search::search_term_query(
        segment.fields,
        segment.doc_in,
        segment.live_docs,
        complete,
        &mut Complete {
            docs: &mut docs,
            at: 0,
        },
    )
    .map_err(engine)?;
    let verified = docs.iter().filter(|d| **d < 0).count();
    // The marked first, each part ascending; keys are distinct, so the
    // unstable sort, which allocates nothing, is enough.
    docs.sort_unstable_by_key(|d| if *d < 0 { (false, !*d) } else { (true, *d) });
    for d in &mut docs {
        if *d < 0 {
            *d = !*d;
        }
    }
    Ok(Candidates { docs, verified })
}

/// Collects a segment's matching documents.
struct Docs(Vec<i32>);

impl lucene_search::collector::Collector for Docs {
    fn collect(&mut self, doc_id: i32) {
        // ALLOC: one entry a stored query of the segment, within the bytes
        // the search reserves for it.
        self.0.push(doc_id);
    }
}

/// The minimums of a segment: its NUMERIC doc values, or single-valued
/// SORTED_NUMERIC ones.
fn minimums<'r>(reader: &'r SegmentReader, field: &str) -> Option<(&'r [u8], &'r NumericEntry)> {
    let info = reader.field_infos().field_by_name(&minimum_field(field))?;
    let (meta, data) = reader.doc_values_for_field(info.number)?;
    let entry = meta.numeric_entry(info.number).or_else(|| {
        meta.sorted_numeric_entry(info.number)
            .filter(|e| e.addresses.is_none())
            .map(|e| &e.numeric)
    })?;
    Some((data, entry))
}

/// The most document terms looked up in one batch.
const BATCH_TERMS: usize = 1_024;

/// The most key and field-name bytes a batch holds before it is looked up,
/// above Lucene's longest term (32,766 bytes), so one term always fits.
const BATCH_BYTES: usize = 64 << 10;

/// The bytes one percolate query's batch of document terms holds: its keys
/// and field names, one key over the limit at most, and a clause a term.
pub(crate) const BATCH_RESERVED: usize =
    2 * BATCH_BYTES + BATCH_TERMS * std::mem::size_of::<Clause>();

/// What one segment's candidates come from.
enum Plan<'r> {
    /// Known already: every live stored query, under a Java range field.
    Done(Vec<i32>),
    /// The postings of `failed` alone.
    Failed,
    /// `failed`, and the stored queries whose count reaches their minimum.
    Count {
        counts: Vec<u32>,
        data: &'r [u8],
        entry: &'r NumericEntry,
    },
}

fn plan<'r>(
    segment: &OpenSegment<'_>,
    reader: Option<&'r SegmentReader>,
    field: &str,
    extracted: &str,
) -> Plan<'r> {
    let Some(reader) = reader else {
        return Plan::Failed;
    };
    if reader
        .field_infos()
        .field_by_name(&range_field(field))
        .is_some()
    {
        let live = segment.live_docs;
        return Plan::Done(
            (0..reader.max_doc)
                .filter(|d| live.is_none_or(|l| usize::try_from(*d).is_ok_and(|d| l.get(d))))
                // ALLOC: one entry a live stored query, within the reserved bytes.
                .collect(),
        );
    }
    // A segment without a single-valued minimum takes `failed` alone: a
    // stored query without a minimum never matches the covering query.
    match (segment.fields.field(extracted), minimums(reader, field)) {
        (Some(_), Some((data, entry))) => Plan::Count {
            // ALLOC: one count a stored query of the segment, within the
            // reserved bytes (`BYTES_A_COUNT` each).
            counts: vec![0u32; usize::try_from(reader.max_doc).unwrap_or(0)],
            data,
            entry,
        },
        _ => Plan::Failed,
    }
}

/// The byte range `offset..offset + length` of `data`, if it is one.
fn range(data: &[u8], offset: i64, length: i64) -> Option<&[u8]> {
    let from = usize::try_from(offset).ok()?;
    let to = from.checked_add(usize::try_from(length).ok()?)?;
    data.get(from..to)
}

/// Looks up `batch`'s document terms in every counting segment, after
/// announcing their dictionary blocks and postings together, so a cold
/// batch waits two round trips however many terms and segments it has.
fn look_up(
    extracted: &str,
    segments: &[OpenSegment<'_>],
    plans: &mut [Plan<'_>],
    batch: &mut lucene_search::BooleanQuery,
) -> Result<(), Failure> {
    if !plans.iter().any(|p| matches!(p, Plan::Count { .. })) {
        batch.should.clear();
        return Ok(());
    }
    // Only a hint, as `IndexSearcher` gives it: a page it could not fetch
    // is fetched by the read. It announces each posting list's first page;
    // a longer list's later pages are read as the walk reaches them.
    let _ = lucene_search::prefetch::prefetch_query(segments, batch);
    for (segment, plan) in segments.iter().zip(plans.iter_mut()) {
        let Plan::Count { counts, .. } = plan else {
            continue;
        };
        for clause in &batch.should {
            // The first batch also announces `failed`, counted apart.
            let Clause::Term(query) = clause else {
                continue;
            };
            if query.field != extracted {
                continue;
            }
            let present = segment
                .fields
                .field(&query.field)
                .is_some_and(|t| t.seek_exact(&query.term).is_some());
            if present {
                lucene_search::search_term_query(
                    segment.fields,
                    segment.doc_in,
                    segment.live_docs,
                    query,
                    &mut Counts(counts),
                )
                .map_err(engine)?;
            }
        }
    }
    batch.should.clear();
    Ok(())
}

/// The live stored queries of `field` in each of `segments` that may match
/// a document whose in-memory segment's terms are `document`, by their
/// numbers in the segment; `readers` are the shard's. With `shortcut`, the
/// candidates that hold `complete` are split off as verified
/// (`PercolatorFieldMapper.percolateQuery`'s `verifiedMatchesQuery`).
///
/// # Errors
/// A segment that cannot be read.
pub(crate) fn candidates(
    segments: &[OpenSegment<'_>],
    readers: &[SegmentReader],
    field: &str,
    document: &BlockTreeFields,
    shortcut: bool,
) -> Result<Vec<Candidates>, Failure> {
    let failed = TermQuery::new(extraction_result_field(field), EXTRACTION_FAILED.as_bytes());
    let complete = shortcut.then(|| {
        TermQuery::new(
            extraction_result_field(field),
            EXTRACTION_COMPLETE.as_bytes(),
        )
    });
    let extracted = extracted_terms_field(field);
    let mut plans: Vec<Plan<'_>> = segments
        .iter()
        .map(|segment| {
            // A segment with stored queries holds documents, so no empty
            // segment at the same base is taken for it.
            let reader = readers
                .iter()
                .find(|r| r.doc_base == segment.doc_base && r.max_doc > 0);
            plan(segment, reader, field, &extracted)
        })
        // ALLOC: one plan a segment, bounded by the shard's segments.
        .collect();
    // The minimums are announced once, a round before the first batch;
    // `failed` is announced with the first batch's terms.
    let minimums: Vec<&[u8]> = plans
        .iter()
        .filter_map(|p| match p {
            Plan::Count { data, entry, .. } => Some([
                range(
                    data,
                    entry.docs_with_field_offset,
                    entry.docs_with_field_length,
                ),
                range(data, entry.values_offset, entry.values_length),
            ]),
            _ => None,
        })
        .flatten()
        .flatten()
        // ALLOC: two ranges a segment, bounded by the shard's segments.
        .collect();
    let _ = lucene_store::prefetch(&minimums);
    let mut batch = lucene_search::BooleanQuery::new();
    // ALLOC: one clause, the batch's first, and `complete` for the shortcut.
    batch.should.push(Clause::Term(failed.clone()));
    if let Some(complete) = &complete {
        batch.should.push(Clause::Term(complete.clone()));
    }
    let counting = plans.iter().any(|p| matches!(p, Plan::Count { .. }));
    let mut bytes = 0usize;
    for (name, own) in document.iter_fields().filter(|_| counting) {
        let mut walk = own.iter();
        while let Some(term) = walk.try_next_term().map_err(engine)? {
            let size = extracted
                .len()
                .saturating_add(name.len())
                .saturating_add(1)
                .saturating_add(term.len());
            if !batch.should.is_empty()
                && (batch.should.len() >= BATCH_TERMS || bytes.saturating_add(size) > BATCH_BYTES)
            {
                look_up(&extracted, segments, &mut plans, &mut batch)?;
                bytes = 0;
            }
            // ALLOC: one key, within the batch's reserved bytes.
            let mut key = Vec::with_capacity(size);
            key.extend_from_slice(name.as_bytes());
            key.push(0);
            key.extend_from_slice(term);
            // ALLOC: one clause, within the batch's reserved bytes.
            batch
                .should
                .push(Clause::Term(TermQuery::new(extracted.clone(), key)));
            bytes = bytes.saturating_add(size);
        }
    }
    look_up(&extracted, segments, &mut plans, &mut batch)?;
    segments
        .iter()
        .zip(plans)
        .map(|(segment, plan)| match plan {
            // Java's candidates here come from its covering query with
            // ranges, which is not built: every live stored query is one,
            // so `complete` says nothing of a match.
            Plan::Done(docs) => Ok(Candidates { docs, verified: 0 }),
            Plan::Failed => split(segment, complete.as_ref(), failed_only(segment, &failed)?),
            Plan::Count {
                mut counts,
                data,
                entry,
            } => {
                lucene_search::search_term_query(
                    segment.fields,
                    segment.doc_in,
                    segment.live_docs,
                    &failed,
                    &mut Failed(&mut counts),
                )
                .map_err(engine)?;
                // ALLOC: empty until a candidate is pushed.
                let mut out = Vec::new();
                for (doc, count) in (0_i32..).zip(counts) {
                    if count == FAILED || (count > 0 && covered(data, entry, doc, count)?) {
                        // ALLOC: one entry a candidate, within the reserved bytes.
                        out.push(doc);
                    }
                }
                split(segment, complete.as_ref(), out)
            }
        })
        // ALLOC: one list a segment.
        .collect()
}

/// Whether `count` terms reach the minimum of stored query `doc`: at least
/// one, and never for a stored query without one (`CoveringScorer`).
fn covered(data: &[u8], entry: &NumericEntry, doc: i32, count: u32) -> Result<bool, Failure> {
    let minimum = numeric_value(data, entry, doc).map_err(engine)?;
    Ok(minimum.is_some_and(|m| i64::from(count) >= m.max(1)))
}

/// The postings of `failed` alone.
fn failed_only(segment: &OpenSegment<'_>, failed: &TermQuery) -> Result<Vec<i32>, Failure> {
    // ALLOC: empty until the collector pushes.
    let mut docs = Docs(Vec::new());
    lucene_search::search_term_query(
        segment.fields,
        segment.doc_in,
        segment.live_docs,
        failed,
        &mut docs,
    )
    .map_err(engine)?;
    Ok(docs.0)
}

#[cfg(test)]
#[path = "percolate_candidates_tests.rs"]
mod tests;
