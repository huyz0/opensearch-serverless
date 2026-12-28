//! The matches of a `percolate` query, found before the query tree is
//! built, as `PercolateQuery` (modules/percolator, OpenSearch 3.10.0) finds
//! them: the given documents are indexed in one in-memory segment, and each
//! stored query of the shard is run over it.
//!
//! The candidates are the stored queries Java's candidate query matches
//! (`percolate_candidates`). Each one's `_source` is read, its query taken
//! from the field, parsed and built against the mapping, and run over the
//! segment. A candidate matches when its query
//! matches a given root document; its score is the query's best score
//! there, as `PercolateQuery` scores with scores needed.

use std::collections::HashMap;
use std::sync::Arc;

use lucene_search::extended_query::{DocAndScoreQuery, ExtendedQuery};
use lucene_search::field_norms::FieldNorms;
use lucene_search::index_searcher::IndexSearcher;
use lucene_search::multi_segment::OpenSegment;
use lucene_search::{BooleanQuery, Clause};
use oss_doc::mapping::json::{self, Json};
use oss_doc::mapping::{FieldType as DocType, Mapping as DocMapping};
use oss_rest::json::{Limits, Tokenizer};
use oss_types::doc_write::DocWrite;

use crate::IndexInfo as _;
use crate::SearchShard;
use crate::ShardKind;
use crate::dsl::queries::More;
use crate::dsl::queries::nested_build::skip_nested;
use crate::dsl::queries::percolate::Percolate;
use crate::dsl::{Query, Recorder, SearchSource};
use crate::failure::Failure;
use crate::knn::KnnResults;
use crate::lucene_query::{QueryContext, to_lucene};
use crate::overlay::{Overlay, estimate_bytes};
use crate::percolate_candidates::candidates;
use crate::search_query_fields::scored_fields;

/// The most bytes a stored query's recorded tokens may take: a document's
/// bound.
const MAX_QUERY_RECORDED_BYTES: usize = 4 << 20;

/// Calls `f` for each `percolate` node a search reaches, with whether its
/// scores are used: through `bool`, `constant_score`, `dis_max`,
/// `function_score`'s query and `nested`, as a top-k `knn` is reached. A
/// `bool`'s `filter` and `must_not` and a `constant_score`'s filter drop
/// scores, as Lucene creates their weights with `COMPLETE_NO_SCORES`; the
/// rest keep the parent's. With `named_scores`, a named query is scored on
/// its own (`MatchedQueriesPhase`), so what it holds is scored. A node
/// anywhere else is refused when the tree is built.
/// With `enter_must_not` false, nothing under a `must_not` is visited.
fn visit<'q>(
    q: &'q Query,
    scored: bool,
    (named_scores, enter_must_not): (bool, bool),
    f: &mut dyn FnMut(&'q Percolate, bool),
) {
    let visit = |q: &'q Query, scored: bool, f: &mut dyn FnMut(&'q Percolate, bool)| {
        visit(q, scored, (named_scores, enter_must_not), f);
    };
    match q {
        Query::Named(n) => visit(&n.query, scored || named_scores, f),
        // In `BooleanQuery.visit`'s order of occurs: must, filter, should,
        // must_not.
        Query::Bool(b) => {
            b.must.iter().for_each(|c| visit(c, scored, f));
            b.filter.iter().for_each(|c| visit(c, false, f));
            b.should.iter().for_each(|c| visit(c, scored, f));
            b.must_not
                .iter()
                .filter(|_| enter_must_not)
                .for_each(|c| visit(c, false, f));
        }
        Query::More(m) => match m.as_ref() {
            More::Percolate(p) => f(p, scored),
            More::ConstantScore { filter, .. } => visit(filter, false, f),
            More::DisMax { queries, .. } => queries.iter().for_each(|q| visit(q, scored, f)),
            More::FunctionScore(fs, _) => {
                if let Some(q) = &fs.query {
                    visit(q, scored, f);
                }
            }
            More::Nested(n, _) => visit(&n.query, scored, f),
            _ => {}
        },
        _ => {}
    }
}

/// Every `percolate` node of `query` that is run before the tree is built,
/// with whether its scores are used; the search's root counts as scored,
/// and with `named_scores` every named query.
pub(crate) fn nodes(query: &Query, named_scores: bool) -> Vec<(&Percolate, bool)> {
    // ALLOC: one entry a percolate query, at most the query's clauses.
    let mut out = Vec::new();
    visit(query, true, (named_scores, true), &mut |p, scored| {
        out.push((p, scored));
    });
    out
}

/// The `percolate` nodes Java's fetch phase finds (`locatePercolatorQuery`):
/// those [`nodes`] finds, but none under a `must_not`, which Lucene's
/// `QueryVisitor` does not enter.
pub(crate) fn fetched(query: &Query) -> Vec<&Percolate> {
    // ALLOC: one entry a percolate query, at most the query's clauses.
    let mut out = Vec::new();
    visit(query, true, (false, false), &mut |p, _| out.push(p));
    out
}

pub(crate) fn engine(e: impl std::fmt::Display) -> Failure {
    // ALLOC: error path; one message.
    Failure::plain("illegal_state_exception", e.to_string())
}

fn shard_failure(reason: String) -> Failure {
    Failure::opensearch("query_shard_exception", reason)
}

/// The index's mapping as the writer reads it, to index the given documents.
pub(crate) fn doc_mapping<S: ShardKind>(
    shard: &SearchShard<S>,
    pinned: bool,
) -> Result<DocMapping, Failure> {
    let text = shard.meta.mapping().json();
    let text = (!text.trim().is_empty()).then_some(text);
    if pinned {
        DocMapping::from_descriptor_pinned(text)
    } else {
        DocMapping::from_descriptor(text)
    }
    // ALLOC: error path; one message.
    .map_err(|e| engine(format!("mapping: {e:?}")))
}

/// `doToQuery`'s checks of the field.
fn check_field(mapping: &DocMapping, field: &str) -> Result<(), Failure> {
    let leaves = mapping.leaves();
    let Some((_, leaf)) = leaves.iter().find(|(path, _)| path == field) else {
        // ALLOC: error path; one message.
        return Err(shard_failure(format!("field [{field}] does not exist")));
    };
    if leaf.ty() != DocType::Percolator {
        // ALLOC: error path; one message.
        return Err(shard_failure(format!(
            "expected field [{field}] to be of type [percolator], but is of type [{}]",
            leaf.ty().name()
        )));
    }
    Ok(())
}

/// The value at the dotted `path` of a stored document's source: a dotted
/// name may be split at any of its dots, `a.b.c` being `a` then `b.c`, or
/// `a.b` then `c`.
fn at_path<'j>(source: &'j Json, path: &str) -> Option<&'j Json> {
    if let Some(v) = source.get(path) {
        return Some(v);
    }
    path.match_indices('.').find_map(|(i, _)| {
        let (head, rest) = path.split_at(i);
        let inner = source.get(head)?;
        at_path(inner, rest.strip_prefix('.')?)
    })
}

/// A stored query's text read as a search body's `query`.
pub(crate) fn parse_stored(query: &str) -> Result<Query, Failure> {
    // ALLOC: one body a stored query, bounded by the stored document.
    let body = format!("{{\"query\":{query}}}");
    let mut rec = Recorder::new(MAX_QUERY_RECORDED_BYTES);
    let mut t = Tokenizer::new(Limits::default());
    t.feed(body.as_bytes(), &mut rec)
        .and_then(|()| t.finish(&mut rec))
        .map_err(|e| e.into_failure())?;
    let source = SearchSource::parse(&rec).map_err(|e| e.into_failure())?;
    Ok(source.query.unwrap_or(Query::MatchAll { boost: 1.0 }))
}

/// A document given to `percolate`, indexed as a write numbered `seq_no`
/// in term 1 at version 1, its id its number.
struct Given<'a> {
    id: String,
    source: &'a str,
    seq_no: i64,
}

impl DocWrite for Given<'_> {
    fn id(&self) -> &str {
        &self.id
    }

    fn source(&self) -> &str {
        self.source
    }

    fn is_deletion(&self) -> bool {
        false
    }

    fn seq_no(&self) -> i64 {
        self.seq_no
    }

    fn primary_term(&self) -> i64 {
        1
    }

    fn version(&self) -> i64 {
        1
    }
}

/// The given documents as writes, numbered from 0.
fn records(documents: &[String]) -> Vec<Given<'_>> {
    documents
        .iter()
        .zip(0_i64..)
        // ALLOC: one id a given document, bounded by the request body.
        .map(|(doc, n)| Given {
            id: n.to_string(),
            source: doc.as_str(),
            seq_no: n,
        })
        // ALLOC: one record a given document, as above.
        .collect()
}

/// The given documents, indexed as the writer would index them.
pub(crate) fn index_documents(
    mapping: &DocMapping,
    documents: &[String],
    (cx, analysis): (
        &QueryContext<'_>,
        Option<Arc<oss_doc::lucene::custom::Registry>>,
    ),
) -> Result<Overlay, Failure> {
    let records = records(documents);
    let modules = cx.pinned.map(|p| p.modules()).unwrap_or_default();
    let bytes = estimate_bytes(&records);
    Overlay::build_over_analyzed(
        mapping,
        &records,
        (-1, bytes),
        &Default::default(),
        &modules,
        analysis,
    )
    .map_err(|e| match e {
        crate::overlay::BuildError::Record { reason, .. } => {
            Failure::plain("mapper_parsing_exception", reason)
        }
        // ALLOC: error path; one message.
        other => engine(format!("{other:?}")),
    })
}

/// The bytes a search's percolate queries hold on a shard of `docs`
/// documents for a result window of `window` hits: for each, the in-memory
/// segment of its documents, a batch of its terms, a count, a candidate and
/// a match a stored query, the slots of each hit it can match, and with
/// `highlighted` the highlight plan's copy of its documents. What the caller
/// reserves before searching.
pub(crate) fn reserved(
    query: Option<&Query>,
    docs: usize,
    window: usize,
    highlighted: bool,
) -> usize {
    let Some(query) = query else {
        return 0;
    };
    nodes(query, false).iter().fold(0usize, |total, (node, _)| {
        let records = records(&node.documents);
        let a_hit = node
            .documents
            .len()
            .saturating_mul(4)
            .saturating_add(crate::percolate_slots::BYTES_A_HIT);
        total
            .saturating_add(estimate_bytes(&records))
            .saturating_add(docs.saturating_mul(BYTES_A_STORED_QUERY))
            .saturating_add(crate::percolate_candidates::BATCH_RESERVED)
            .saturating_add(window.min(docs).saturating_mul(a_hit))
            .saturating_add(if highlighted {
                copied(&node.documents)
            } else {
                0
            })
    })
}

/// The highlight plan's copy of `documents`, held for the response.
fn copied(documents: &[String]) -> usize {
    documents.iter().fold(0usize, |n, d| {
        n.saturating_add(d.len())
            .saturating_add(std::mem::size_of::<String>())
    })
}

/// What one stored query costs at the pass's peak: its count of matched
/// terms (4 bytes), its number among the segment's candidates (4 bytes, 8
/// once the list doubles), the stored-field
/// prefetch's chunk range and slice for it (16 each), its match's document
/// and score (8, 16 once doubled), its place among the matches the
/// highlighter cannot read (4, 8 once doubled), `DocAndScoreQuery`'s split copy of those
/// (8) and the segment's local numbers taken from it (4).
const BYTES_A_STORED_QUERY: usize = 84;

// The count of matched terms, candidates doubled, the prefetch's range and
// slice, matches doubled, unreadable matches doubled, their split copy and
// a segment's local numbers.
const _: () = assert!(
    BYTES_A_STORED_QUERY
        >= crate::percolate_candidates::BYTES_A_COUNT + 2 * 4 + 16 + 16 + 2 * 8 + 2 * 4 + 8 + 4
);

/// The best score of `query` over the given documents' roots, if it
/// matches one.
pub(crate) fn best_score(
    overlay: &Overlay,
    query: BooleanQuery,
    mapping: &crate::mapping::Mapping,
) -> Result<Option<f32>, Failure> {
    let Some(reader) = overlay.reader() else {
        return Ok(None);
    };
    let query = skip_nested(query, mapping);
    let fields = scored_fields(&query);
    let owned = reader.field_norms_by_field(&fields).map_err(engine)?;
    // ALLOC: one entry a segment, one segment.
    let norms: Vec<Option<&HashMap<String, FieldNorms<'_>>>> = owned.iter().map(Some).collect();
    let mut opened = reader.open_segments().map_err(engine)?;
    // The segment is in memory: its points cost nothing to open.
    opened.open_points().map_err(engine)?;
    let segments = opened.as_open_segments();
    let searcher = IndexSearcher::new(&segments, &norms).map_err(engine)?;
    let top = searcher.search(&query, 1).map_err(engine)?;
    Ok(top.score_docs.first().map(|d| d.score))
}

/// The stored query of shard document `doc` in `node`'s field, built
/// against `stored_cx`; `None` when the document holds none.
pub(crate) fn stored_query<S: ShardKind>(
    shard: &SearchShard<S>,
    doc: i32,
    node: &Percolate,
    stored_cx: &QueryContext<'_>,
) -> Result<Option<BooleanQuery>, Failure> {
    let Some(source) = crate::response::stored_source(shard, doc).map_err(engine)? else {
        return Ok(None);
    };
    built_from(&source, &node.field, stored_cx)
}

/// The query in `field` of stored source `source`, built against
/// `stored_cx`; `None` when the source holds none.
pub(crate) fn built_from(
    source: &[u8],
    field: &str,
    stored_cx: &QueryContext<'_>,
) -> Result<Option<BooleanQuery>, Failure> {
    // ALLOC: one stored document's tree at a time, bounded by its source.
    let source = json::parse(source).map_err(|e| engine(format!("{e:?}")))?;
    let Some(stored) = at_path(&source, field) else {
        return Ok(None);
    };
    let query = parse_stored(&stored.to_json())?;
    to_lucene(&query, stored_cx).map(Some)
}

/// How a stored query of `shard` reads a field its mapping lacks: as text
/// under `index.percolator.map_unmapped_fields_as_text`, else leniently, so
/// one an earlier version accepted still runs.
pub(crate) fn unmapped_rule<S: ShardKind>(shard: &SearchShard<S>) -> crate::unmapped::Unmapped {
    if crate::unmapped::maps_unmapped_as_text(shard.meta.settings()) {
        crate::unmapped::Unmapped::AsText
    } else {
        crate::unmapped::Unmapped::Lenient
    }
}

/// The score of the stored query of shard document `doc` over the given
/// documents, if it matches one of them.
fn verify<S: ShardKind>(
    shard: &SearchShard<S>,
    doc: i32,
    node: &Percolate,
    (overlay, stored_cx): (&Overlay, &QueryContext<'_>),
    cx: &QueryContext<'_>,
    unreadable: &mut Unreadable,
) -> Result<Option<f32>, Failure> {
    let Some(built) = stored_query(shard, doc, node, stored_cx)? else {
        return Ok(None);
    };
    let what = crate::search_query_fields::unhighlightable(&built);
    let score = best_score(overlay, built, cx.mapping)?;
    if let (Some(what), Some(_)) = (what, score) {
        unreadable.1.get_or_insert(what);
        // ALLOC: one entry a match the highlighter cannot read, within the
        // matches' reservation.
        unreadable.0.push(doc);
    }
    Ok(score)
}

/// The matches whose stored query the highlighter cannot read, and what the
/// first is.
type Unreadable = (Vec<i32>, Option<&'static str>);

/// What a stored query is built against over `overlay`: the search's
/// mapping and analysers, with the shard's unmapped-field rule.
pub(crate) fn stored_context<'a, S: ShardKind>(
    shard: &SearchShard<S>,
    overlay: &Overlay,
    cx: &QueryContext<'a>,
) -> QueryContext<'a> {
    let unmapped = unmapped_rule(shard);
    QueryContext {
        mapping: cx.mapping,
        analyzer: cx.analyzer,
        max_doc: overlay.doc_count(),
        knn: None,
        pinned: cx.pinned,
        custom: cx.custom,
        now_millis: cx.now_millis,
        shard: None,
        volatile: None,
        unmapped,
    }
}

/// Finds the matches of each of `nodes` over `segments` of `shard`, and
/// records each as a fixed set of documents and scores in `results`.
pub(crate) fn run<S: ShardKind>(
    shard: &SearchShard<S>,
    segments: &[OpenSegment<'_>],
    nodes: &[(&Percolate, bool)],
    cx: &QueryContext<'_>,
    results: &mut KnnResults,
) -> Result<(), Failure> {
    if nodes.is_empty() {
        return Ok(());
    }
    let pinned = cx.pinned.is_some_and(|p| !p.modules().is_empty());
    let mapping = doc_mapping(shard, pinned)?;
    // ALLOC: one entry a segment.
    let bases: Vec<i32> = segments.iter().map(|s| s.doc_base).collect();
    let readers = shard.reader.segment_readers();
    for &(node, scored) in nodes {
        if node.documents.is_empty() {
            return Err(Failure::plain(
                "illegal_state_exception",
                "no document to percolate",
            ));
        }
        check_field(&mapping, &node.field)?;
        let overlay = index_documents(
            &mapping,
            &node.documents,
            (cx, shard.meta.analysis().0.clone()),
        )?;
        let stored_cx = stored_context(shard, &overlay, cx);
        let Some(own) = overlay.reader() else {
            return Err(engine("the given documents built no segment"));
        };
        let opened_own = own.open_segments().map_err(engine)?;
        let own = opened_own.as_open_segments();
        // Every given document is in the one segment, so its terms are all
        // the documents' terms.
        let [only] = own.as_slice() else {
            return Err(engine("the given documents built more than one segment"));
        };
        let terms = only.fields;
        // Java's shortcut (`PercolatorFieldMapper.percolateQuery`): with no
        // scores to give and one document without nested ones, a candidate
        // marked `complete` matches unverified, with Java's no-score 0.
        let shortcut = !scored && overlay.doc_count() == 1 && only.max_doc == Some(1);
        let found = candidates(segments, readers, &node.field, terms, shortcut)?;
        // ALLOC: one entry a match, at most the candidates.
        let mut pairs = Vec::new();
        // ALLOC: none until a match the highlighter cannot read.
        let mut unreadable: Unreadable = (Vec::new(), None);
        for (segment, found) in segments.iter().zip(found) {
            pairs.extend(
                found
                    .verified()
                    .iter()
                    .map(|local| (segment.doc_base.saturating_add(*local), 0.0)),
            );
            let docs = found.to_verify();
            if docs.is_empty() {
                continue;
            }
            let reader = readers
                .iter()
                .find(|r| r.doc_base == segment.doc_base && r.max_doc > 0);
            // The fetch phase's prefetch: the chunks of every candidate's
            // stored fields arrive as one batch, not one read a query.
            if let Some(reader) = reader {
                reader.prefetch_stored_documents(docs).map_err(engine)?;
            }
            for &local in docs {
                let doc = segment.doc_base.saturating_add(local);
                let at = (&overlay, &stored_cx);
                if let Some(score) = verify(shard, doc, node, at, cx, &mut unreadable)? {
                    pairs.push((doc, score));
                }
            }
        }
        drop(own);
        drop(opened_own);
        if node.documents.len() > 1 {
            // Kept for the slots of the hits, within the reservation the
            // segment already holds for the search.
            results.keep_overlay(std::ptr::from_ref(node).addr(), overlay);
        }
        if let (docs, Some(what)) = unreadable {
            results.keep_unhighlightable(std::ptr::from_ref(node).addr(), docs, what);
        }
        results.insert_at(
            std::ptr::from_ref(node).addr(),
            // ALLOC: one box a percolate query.
            Clause::Extended(Box::new(ExtendedQuery::DocAndScore(DocAndScoreQuery::new(
                pairs, &bases,
            )))),
        );
    }
    Ok(())
}

#[cfg(test)]
#[path = "percolate_tests.rs"]
mod tests;
