//! `inner_hits` of a `collapse` on one shard: `ExpandSearchPhase`
//! (server/src/main/java/org/opensearch/action/search/ExpandSearchPhase.java)
//! at OpenSearch 3.10.0. Each group's hit is expanded by one search for
//! each definition: the search's query with the group's value as a filter,
//! and its `post_filter`. Stock sends these as a multi-search; here they run
//! on the shard the search already holds open, which a collapse is limited
//! to, so they cost no object-store request on a warm shard.

use std::collections::HashMap;

use lucene_search::field_norms::FieldNorms;
use lucene_search::multi_segment::OpenSegment;
use lucene_search::{BooleanQuery, Clause};
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::dsl::queries::More;
use crate::dsl::values::Value as DslValue;
use crate::dsl::{BoolQuery, Query, SearchSource};
use crate::failure::Failure;
use crate::fetch::docvalue_fields::Value;
use crate::fetch::source_filter::SourceFilter;
use crate::lucene_query::{QueryContext, shard_failure, to_lucene};
use crate::search::{Hit, Hits, ShardError};
use crate::search_collapse::Plan;
use crate::search_inner_hits::{MAX_INNER_RESULT_WINDOW, ParentInner};
use crate::search_sort::{Sort, sort_fields};
use crate::search_top::{TopOptions, collect_top};

/// The norms of each segment a group search scores with.
type Norms<'a, 'n> = &'a [Option<&'a HashMap<String, FieldNorms<'n>>>];

/// The most group searches one search runs: its `size` times its definitions.
pub const MAX_GROUP_SEARCHES: usize = 1_000;

/// What a group search counts exactly, as a search's default
/// `track_total_hits`.
const TRACKED: u64 = 10_000;

/// One `inner_hits` definition of a collapse, checked and with its sort built.
struct Definition {
    name: String,
    from: usize,
    size: usize,
    sort: Sort,
    source: SourceFilter,
}

/// The definitions a search's collapse expands each group by.
pub(crate) struct ExpandPlan {
    definitions: Vec<Definition>,
}

/// The hits of one group under one definition, as a group search answers.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupHits {
    /// The name the hits are written under.
    pub name: String,
    /// How many documents of the group matched, exactly when `exact`.
    pub total: u64,
    /// Whether `total` is exact rather than a lower bound.
    pub exact: bool,
    /// The best score; `None` when sorted by fields.
    pub max_score: Option<f32>,
    /// The hits after `from`, at most `size`.
    pub hits: Vec<Hit>,
    /// The hits' `_source`: whole, or none.
    pub source: SourceFilter,
}

fn refuse(reason: &str) -> ShardError {
    ShardError::bad_request(Failure::plain("illegal_argument_exception", reason))
}

/// The plan of `source`'s collapse `inner_hits`; `None` without any.
///
/// # Errors
/// A collapse field that is not indexed (as stock), and, as not served, a
/// window over [`MAX_INNER_RESULT_WINDOW`], more than [`MAX_GROUP_SEARCHES`]
/// group searches, named queries or a nested query's `inner_hits` beside
/// them, or a sort the shard cannot build.
pub(crate) fn plan<S: BlobStore + 'static>(
    source: &SearchSource,
    shard: &OpenShard<S>,
    index: &str,
    cx: &QueryContext<'_>,
    nested_inner: bool,
) -> Result<Option<ExpandPlan>, ShardError> {
    let Some(specs) = source
        .collapse
        .as_ref()
        .map(|c| &c.inner_hits)
        .filter(|h| !h.is_empty())
    else {
        return Ok(None);
    };
    let field = source.collapse.as_ref().map_or("", |c| c.field.as_str());
    if shard.meta.mapping.get(field).is_some_and(|f| !f.indexed) {
        // ALLOC: error path; one message.
        return Err(refuse(&format!(
            "cannot expand `inner_hits` for collapse field `{field}`, only indexed field can \
             retrieve `inner_hits`"
        )));
    }
    let named = |q: Option<&Query>| q.is_some_and(|q| !crate::search_named::collect(q).is_empty());
    if named(source.query.as_ref()) || named(source.post_filter.as_ref()) {
        return Err(refuse(
            "named queries beside a [collapse] with [inner_hits] are not supported by this node yet",
        ));
    }
    if nested_inner {
        return Err(refuse(
            "[inner_hits] of a nested query beside a [collapse] with [inner_hits] is not \
             supported by this node yet",
        ));
    }
    let searches = source.size.saturating_mul(specs.len());
    if searches > MAX_GROUP_SEARCHES {
        // ALLOC: error path; one message.
        return Err(refuse(&format!(
            "[collapse] [inner_hits] would run {searches} group searches, over the \
             {MAX_GROUP_SEARCHES} this node runs for one search"
        )));
    }
    // ALLOC: one definition an `inner_hits`, bounded by the request body.
    let mut definitions = Vec::with_capacity(specs.len());
    for spec in specs {
        let name = spec.name.as_deref().unwrap_or_default();
        let window = spec.from.saturating_add(spec.size);
        if window > MAX_INNER_RESULT_WINDOW {
            // ALLOC: error path; one message.
            return Err(refuse(&format!(
                "[collapse] [inner_hits] [{name}] asks for from + size of [{window}], over the \
                 [{MAX_INNER_RESULT_WINDOW}] this node serves for a group"
            )));
        }
        crate::search_sort_nested::refuse_script(&spec.sort, "in inner hits")?;
        definitions.push(Definition {
            // ALLOC: one name a definition.
            name: name.to_owned(),
            from: spec.from,
            size: spec.size,
            sort: sort_fields(&spec.sort, shard, index, Some(cx))?,
            source: SourceFilter {
                skip: spec.source_skip,
                ..SourceFilter::default()
            },
        });
    }
    Ok(Some(ExpandPlan { definitions }))
}

/// The most bytes the group hits of `source` hold until the response is
/// written: for each group (no more than `size` or the shard's documents),
/// each definition's window with its sort values.
pub(crate) fn reserved<S: BlobStore + 'static>(
    source: &SearchSource,
    shard: &OpenShard<S>,
) -> usize {
    let Some(collapse) = &source.collapse else {
        return 0;
    };
    let docs = usize::try_from(shard.reader.max_doc()).unwrap_or(0);
    let each = collapse.inner_hits.iter().fold(0usize, |total, d| {
        let window = d
            .from
            .saturating_add(d.size)
            .min(MAX_INNER_RESULT_WINDOW)
            .min(docs);
        total.saturating_add(crate::search::window_bytes(window, &d.sort, shard))
    });
    source.size.min(docs).saturating_mul(each)
}

/// Whether a group search of `expand` reads points: a sort on a number, or
/// the group filter of `collapse`'s number field.
pub(crate) fn reads_points(expand: Option<&ExpandPlan>, collapse: Option<&Plan>) -> bool {
    let Some(expand) = expand else {
        return false;
    };
    collapse.is_some_and(Plan::numeric)
        || expand.definitions.iter().any(|d| {
            d.sort
                .as_ref()
                .is_some_and(|(_, kinds)| crate::search_sort::reads_points(kinds))
        })
}

impl ExpandPlan {
    /// The groups of `hits`' hits, each hit's under every definition: the
    /// search's `query` narrowed to the group, and its `post_filter`. As
    /// stock adds the query only when the search has one, a search without
    /// one scores its group hits 0: its query, which still holds what the
    /// shard adds to every search, is then a filter.
    pub(crate) fn fill<S: BlobStore + 'static>(
        &self,
        collapse: &Plan,
        (shard, segments, norms): (&OpenShard<S>, &[OpenSegment<'_>], Norms<'_, '_>),
        (source, query): (&SearchSource, &BooleanQuery),
        hits: &Hits,
        (cx, index): (&QueryContext<'_>, &str),
    ) -> Result<Vec<ParentInner>, ShardError> {
        let failed = |f| ShardError::of_query(shard_failure(f, index, &shard.meta.uuid));
        let post = source
            .post_filter
            .as_ref()
            .map(|f| to_lucene(f, cx))
            .transpose()
            .map_err(failed)?;
        let hits = &hits.hits;
        // ALLOC: one reader a segment.
        let readers: Vec<&_> = shard.reader.segment_readers().iter().collect();
        // ALLOC: one entry a hit, at most the result window.
        let mut out = Vec::with_capacity(hits.len());
        for hit in hits {
            let value = collapse
                .value(&readers, hit.doc)
                .map_err(ShardError::engine)?;
            let group = to_lucene(&group_filter(collapse.field(), value), cx).map_err(failed)?;
            let grouped = grouped(source.query.is_some(), query, group);
            let narrowed = match &post {
                Some(p) => crate::search_post_filter::narrowed(&grouped, p.clone()),
                None => grouped,
            };
            // ALLOC: one result a definition, bounded by the request body.
            let mut expanded = Vec::with_capacity(self.definitions.len());
            for d in &self.definitions {
                let mut top = collect_top(
                    segments,
                    shard,
                    norms,
                    &narrowed,
                    d.sort.as_ref(),
                    d.from.saturating_add(d.size),
                    0,
                    TRACKED,
                    None,
                    TopOptions::default(),
                )?;
                // ALLOC: the hits after `from`, at most the definition's window.
                let kept = top.hits.split_off(d.from.min(top.hits.len()));
                expanded.push(GroupHits {
                    // ALLOC: one name a group a definition, bounded by the request body.
                    name: d.name.clone(),
                    total: top.total,
                    exact: top.exact,
                    max_score: top.max_score,
                    hits: kept,
                    // ALLOC: a filter with no patterns.
                    source: d.source.clone(),
                });
            }
            out.push(ParentInner {
                doc: hit.doc,
                // ALLOC: empty; a collapse has no nested inner hits.
                results: Vec::new(),
                expanded,
            });
        }
        Ok(out)
    }
}

/// The group search: `query` scored and the group required, or with no
/// query of the search's own, both required and unscored.
fn grouped(scored: bool, query: &BooleanQuery, group: BooleanQuery) -> BooleanQuery {
    // ALLOC: one copy of the search's query a group, bounded by the request body.
    let query = Clause::Boolean(Box::new(query.clone()));
    // ALLOC: one box a group.
    let group = Clause::Boolean(Box::new(group));
    if scored {
        BooleanQuery {
            // ALLOC: one clause.
            must: vec![query],
            // ALLOC: one clause.
            filter: vec![group],
            ..BooleanQuery::default()
        }
    } else {
        BooleanQuery {
            // ALLOC: two clauses.
            filter: vec![query, group],
            ..BooleanQuery::default()
        }
    }
}

/// `ExpandSearchPhase`'s group filter: a match of the group's value, or no
/// value at all for the group without one.
fn group_filter(field: &str, value: Option<Value>) -> Query {
    // ALLOC: one name a group.
    let field = field.to_owned();
    let value = match value {
        // ALLOC: one value a group, the term's own bytes.
        Some(Value::Term(t)) => DslValue::Str(String::from_utf8_lossy(&t).into_owned()),
        // ALLOC: one number's text a group.
        Some(Value::Long(n)) => DslValue::Number(n.to_string()),
        // ALLOC: as above.
        Some(Value::Double(n)) => DslValue::Number(n.to_string()),
        None => {
            return Query::Bool(Box::new(BoolQuery {
                // ALLOC: one clause.
                must_not: vec![Query::More(Box::new(More::Exists { field, boost: 1.0 }))],
                adjust_pure_negative: true,
                boost: 1.0,
                ..BoolQuery::default()
            }));
        }
    };
    Query::Term {
        field,
        value,
        boost: 1.0,
    }
}

#[cfg(test)]
#[path = "search_collapse_inner_tests.rs"]
mod tests;
