//! Highlighting the documents a `percolate` query was given, as
//! `PercolatorHighlightSubFetchPhase` (modules/percolator, OpenSearch
//! 3.10.0) does: for each hit, each matched slot's document is highlighted
//! with the hit's stored query, and its fields join the hit's `highlight`,
//! named `<field>`, `<slot>_<field>` with several documents, and prefixed
//! `<name>_` with several percolates.
//!
//! The search keeps what this needs on the highlight plan; the hit's stored
//! query is built again while the hit is written, from the `_source` the
//! response has read, as the verification built it, with its scratch
//! reserved first.

use crate::IndexInfo as _;
use std::io::{self, Write};
use std::sync::Arc;

use crate::ShardKind;
use lucene_analysis::Analyzer;
use lucene_search::{BooleanQuery, Clause};

use crate::SearchShard;
use crate::dsl::SearchSource;
use crate::fetch::docvalue_fields::{HitField, ValueKind};
use crate::fetch::highlight::{self, Highlighters, MAX_ANALYZED_OFFSET, Plan};
use crate::fetch::source_filter::scratch_bytes;
use crate::fetch::source_map::java_hash_order;
use crate::lucene_query::QueryContext;
use crate::search::{Hits, ShardError};

/// What highlighting a search's percolate queries needs once its hits are
/// known.
#[derive(Clone, Debug, PartialEq)]
pub struct Percolated {
    /// Each percolate `locatePercolatorQuery` finds, in its order.
    nodes: Vec<Node>,
    /// The search's `now`, so a stored query's date math reads as it did.
    now_millis: Option<i64>,
}

/// One percolate query.
#[derive(Clone, Debug, PartialEq)]
struct Node {
    /// Its `_percolator_document_slot` field.
    slot_field: String,
    /// `<name>_`, when the search has several percolates.
    prefix: Option<String>,
    /// Its percolator field.
    field: String,
    /// Its given documents.
    documents: Vec<String>,
}

fn refused(reason: &str) -> ShardError {
    ShardError {
        status: 400,
        failure: crate::failure::Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!("{reason} is not supported by this node yet"),
        ),
    }
}

/// What would fail while a hit is written, refused before the response
/// starts: an index that pins an analyzer, whose modules the render does not
/// hold, and a given document the highlighter would refuse.
fn refuse_before(
    pinned: Option<&dyn crate::pinned::PinnedTokens>,
    documents: &[String],
) -> Result<(), ShardError> {
    if pinned.is_some_and(|p| !p.modules().is_empty()) {
        return Err(refused(
            "highlighting a percolate query on an index that pins an analyzer",
        ));
    }
    if documents.iter().any(|d| d.len() > MAX_ANALYZED_OFFSET) {
        return Err(refused(
            "highlighting a percolated document over 1,000,000 bytes",
        ));
    }
    Ok(())
}

/// Refuses a hit of `node` on this page whose stored query the highlighter
/// cannot read, as the verification recorded it.
fn refuse_unreadable(
    node: &crate::dsl::queries::percolate::Percolate,
    slot_field: &str,
    cx: &QueryContext<'_>,
    hits: &Hits,
) -> Result<(), ShardError> {
    let addr = std::ptr::from_ref(node).addr();
    let Some((docs, what)) = cx.knn.and_then(|a| a.unhighlightable(addr)) else {
        return Ok(());
    };
    let slots = hits
        .fields
        .iter()
        .find(|f| f.kind == ValueKind::PercolatorSlots && f.name == slot_field)
        .and_then(|f| f.slots.as_ref());
    let shown = |doc: i32| slots.is_some_and(|s| s.of(doc).is_some());
    if hits
        .hits
        .iter()
        .any(|h| docs.contains(&h.doc) && shown(h.doc))
    {
        // ALLOC: error path; one message.
        return Err(refused(&format!("highlighting {what} query")));
    }
    Ok(())
}

/// The highlight plan of `source` over `query`, with what its percolate
/// queries need to highlight their documents. What would fail while a hit
/// is written is refused here, before the response starts.
pub(crate) fn plan<S: ShardKind>(
    spec: &crate::fetch::highlight_parse::HighlightSpec,
    shard: &SearchShard<S>,
    (source, cx): (&SearchSource, &QueryContext<'_>),
    query: &BooleanQuery,
    hits: &Hits,
) -> Result<Option<Plan>, ShardError> {
    let Some(mut plan) =
        highlight::plan(spec, (shard.meta.mapping(), shard.meta.analysis()), query)?
    else {
        return Ok(None);
    };
    let fetched = source
        .query
        .as_ref()
        .map(crate::percolate::fetched)
        .unwrap_or_default();
    let single = fetched.len() == 1;
    // ALLOC: one entry a percolate query that matched a hit, at most the query's clauses.
    let mut nodes = Vec::new();
    for node in fetched {
        let slot_field = crate::percolate_slots::field_name(node, single);
        if !hits
            .fields
            .iter()
            .any(|f| f.kind == ValueKind::PercolatorSlots && f.name == slot_field)
        {
            continue;
        }
        refuse_before(cx.pinned, &node.documents)?;
        refuse_unreadable(node, &slot_field, cx, hits)?;
        nodes.push(Node {
            slot_field,
            // ALLOC: one name a percolate query.
            prefix: (!single).then(|| node.name.clone().unwrap_or_else(|| node.field.clone())),
            // ALLOC: as above.
            field: node.field.clone(),
            // ALLOC: one copy of the given documents, which the search
            // reserves when it highlights (`percolate::reserved`).
            documents: node.documents.clone(),
        });
    }
    if !nodes.is_empty() {
        // ALLOC: one box a search.
        plan.percolate = Some(Arc::new(Percolated {
            nodes,
            now_millis: source.now_millis,
        }));
    }
    Ok(Some(plan))
}

/// Writes `,"highlight":{...}` for the hit of global document `doc`, whose
/// stored source is `source`: its own fields, then each percolated
/// document's under its name, a later name replacing an earlier one in its
/// place, as `HashMap.put` does. `reserve` grants scratch beyond `scratch`,
/// which it raises.
///
/// # Errors
/// As [`Highlighters::write`], a refused reservation, or a stored query
/// that no longer builds.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write<S: ShardKind>(
    out: &mut dyn Write,
    own: &mut Highlighters<'_>,
    plan: &Plan,
    (shard, fields, doc): (&SearchShard<S>, &[HitField], i32),
    source: &[u8],
    reserve: &mut dyn FnMut(usize) -> io::Result<()>,
    scratch: &mut usize,
) -> io::Result<()> {
    let mut shown = own.fragments(source)?;
    let Some(percolated) = plan.percolate.as_deref() else {
        return highlight::write_shown(out, &shown);
    };
    let matched = || {
        percolated
            .nodes
            .iter()
            .filter_map(|n| slots_of(fields, n, doc).map(|s| (n, s)))
    };
    let need = need(plan, source.len(), matched());
    if let Some(more) = need.checked_sub(*scratch).filter(|n| *n > 0) {
        reserve(more)?;
        *scratch = need;
    }
    for (node, slots) in matched() {
        let analyzer = Analyzer::standard(None);
        let cx = QueryContext {
            mapping: shard.meta.mapping(),
            analyzer: &analyzer,
            max_doc: i32::try_from(node.documents.len()).unwrap_or(i32::MAX),
            knn: None,
            pinned: None,
            custom: shard.meta.analysis().0.as_deref(),
            now_millis: percolated.now_millis,
            shard: None,
            volatile: None,
            unmapped: crate::percolate::unmapped_rule(shard),
        };
        let Some(built) = crate::percolate::built_from(source, &node.field, &cx)
            .map_err(|f| io::Error::other(f.reason))?
        else {
            continue;
        };
        if let Some(what) = crate::search_query_fields::unhighlightable(&built) {
            // ALLOC: error path; one message.
            return Err(io::Error::other(format!(
                "highlighting {what} query is not supported by this node yet"
            )));
        }
        // ALLOC: one box for the stored query built above, reserved above.
        let query = Clause::Boolean(Box::new(built));
        let mut theirs = Highlighters::with_query(&query, &plan.fields)?;
        for &slot in slots {
            let Some(document) = usize::try_from(slot)
                .ok()
                .and_then(|s| node.documents.get(s))
            else {
                continue;
            };
            let mut found = theirs.fragments(document.as_bytes())?;
            // ALLOC: one name a field that shows something.
            let names: Vec<&str> = found.iter().map(|(n, _)| n.as_str()).collect();
            // ALLOC: one index a field that shows something.
            let mut order = Vec::new();
            java_hash_order(&names, &mut order);
            drop(names);
            for &i in &order {
                let Some((name, fragments)) = found.get_mut(i) else {
                    continue;
                };
                let name = put_name(node, node.documents.len() == 1, slot, name);
                let fragments = std::mem::take(fragments);
                match shown.iter_mut().find(|(n, _)| *n == name) {
                    Some(entry) => entry.1 = fragments,
                    None => shown.push((name, fragments)),
                }
            }
        }
    }
    highlight::write_shown(out, &shown)
}

/// The slots of `node` that global document `doc` matched, if any.
fn slots_of<'f>(fields: &'f [HitField], node: &Node, doc: i32) -> Option<&'f [u32]> {
    fields
        .iter()
        .find(|f| f.kind == ValueKind::PercolatorSlots && f.name == node.slot_field)
        .and_then(|f| f.slots.as_ref())
        .and_then(|s| s.of(doc))
}

/// The name a percolated document's field is kept under.
fn put_name(node: &Node, one_document: bool, slot: u32, field: &str) -> String {
    match (&node.prefix, one_document) {
        // ALLOC: one name a field that shows something.
        (None, true) => field.to_owned(),
        // ALLOC: as above.
        (None, false) => format!("{slot}_{field}"),
        // ALLOC: as above.
        (Some(p), true) => format!("{p}_{field}"),
        // ALLOC: as above.
        (Some(p), false) => format!("{p}_{slot}_{field}"),
    }
}

/// The scratch highlighting the `matched` slots of each percolate holds
/// for a hit of `len` bytes of source: one stored query's tree, parse and
/// build at a time (each bounded by the source's tokens and text), the most
/// any one document's highlighting holds, and every document's fragments of
/// every percolate, kept to merge until the hit is written.
fn need<'a>(
    plan: &Plan,
    len: usize,
    matched: impl Iterator<Item = (&'a Node, &'a [u32])>,
) -> usize {
    let tags = plan
        .fields
        .iter()
        .map(|f| {
            f.options
                .pre_tag
                .len()
                .saturating_add(f.options.post_tag.len())
        })
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let documents = matched.flat_map(|(node, slots)| {
        slots
            .iter()
            .filter_map(|s| usize::try_from(*s).ok().and_then(|s| node.documents.get(s)))
    });
    let (most, kept) = documents.fold((0usize, 0usize), |(most, kept), d| {
        (
            most.max(highlight::scratch_for(d.len(), plan)),
            kept.saturating_add(d.len().saturating_mul(tags).saturating_mul(4)),
        )
    });
    highlight::scratch_for(len, plan)
        .saturating_add(scratch_bytes(len).saturating_mul(3))
        .saturating_add(most)
        .saturating_add(kept)
}

#[cfg(test)]
#[path = "percolate_highlight_tests.rs"]
mod tests;
