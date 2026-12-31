//! Running the `knn` queries of a search.
//!
//! A `knn` query is Lucene's `AbstractKnnVectorQuery.rewrite`: the best `k`
//! of the whole shard, the filter applied while the graph is walked, the
//! answer a fixed set of documents with their scores. So it is computed
//! once, over the shard's open segments, before the query tree is built; the
//! builder takes each node's answer from [`KnnResults`] by the node's identity.

use std::collections::HashMap;

use lucene_search::Clause;
use lucene_search::extended_query::{DocAndScoreQuery, ExtendedQuery};
use lucene_search::knn_search::knn_top_hits_options;
use lucene_search::multi_segment::OpenSegment;

use crate::IndexInfo as _;
use crate::dsl::Query;
use crate::dsl::queries::More;
use crate::dsl::queries::knn::{Knn, MethodParameters, Mode};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, build};
use crate::mapping::{Engine, KnnField};
use model::{check_model_method, check_model_query, model_field};

mod byte;
mod effort;
mod exact;
mod exact_score;
pub mod explain;
pub(crate) use effort::reserved as effort_bytes;
pub use effort::{SearchEffort, index_effort, needs_index_effort};
mod model;
pub mod models;
mod native_params;
mod nested;
mod radial;
pub(crate) use radial::radial;
use radial::{mode_name, threshold};
pub mod sample;
pub mod stats;
mod traversal;
pub use traversal::native_ann_bytes;
pub(crate) use traversal::reaches_vector;

/// The answer of each `knn` node of a query.
#[derive(Default)]
pub struct KnnResults {
    by_node: HashMap<usize, Clause>,
    /// The `nested` path around each node that has one.
    scopes: HashMap<usize, String>,
    /// The in-memory segment of each `percolate` node of several documents.
    overlays: HashMap<usize, crate::overlay::Overlay>,
    /// The matches of each `percolate` node whose stored query the
    /// highlighter cannot read, with what it is.
    unhighlightable: HashMap<usize, (Vec<i32>, &'static str)>,
    /// Keep admitted vector pages through query execution, including inline clauses.
    _residency: Option<effort::Residency>,
}

impl KnnResults {
    /// The answer of `node`, `None` for a node that was not run.
    pub fn get(&self, node: &Knn) -> Option<Clause> {
        self.by_node.get(&std::ptr::from_ref(node).addr()).cloned()
    }

    /// The answer found for the node at address `addr` before the tree was
    /// built, such as a `percolate` query's matches.
    pub fn answer_at(&self, addr: usize) -> Option<Clause> {
        self.by_node.get(&addr).cloned()
    }

    /// [`KnnResults::answer_at`], borrowed.
    pub(crate) fn answer_ref(&self, addr: usize) -> Option<&Clause> {
        self.by_node.get(&addr)
    }

    /// Keeps the in-memory segment of the `percolate` node at `addr`.
    pub(crate) fn keep_overlay(&mut self, addr: usize, overlay: crate::overlay::Overlay) {
        self.overlays.insert(addr, overlay);
    }

    /// The in-memory segment kept for the `percolate` node at `addr`.
    pub(crate) fn overlay(&self, addr: usize) -> Option<&crate::overlay::Overlay> {
        self.overlays.get(&addr)
    }

    /// Keeps the matches of the `percolate` node at `addr` whose stored
    /// query the highlighter cannot read, `what` naming the first.
    pub(crate) fn keep_unhighlightable(&mut self, addr: usize, docs: Vec<i32>, what: &'static str) {
        self.unhighlightable.insert(addr, (docs, what));
    }

    /// [`KnnResults::keep_unhighlightable`]'s matches for `addr`.
    pub(crate) fn unhighlightable(&self, addr: usize) -> Option<&(Vec<i32>, &'static str)> {
        self.unhighlightable.get(&addr)
    }

    /// Records `answer` as the node at address `addr`'s.
    pub(crate) fn insert_at(&mut self, addr: usize, answer: Clause) {
        self.by_node.insert(addr, answer);
    }

    /// The path of the `nested` query around `node`.
    pub fn scope(&self, node: &Knn) -> Option<&str> {
        self.scopes
            .get(&std::ptr::from_ref(node).addr())
            .map(String::as_str)
    }
}

/// Calls `f` for each `knn` node of `query` that a search reaches, with the
/// path of the `nested` query around it, if any: those reached through
/// `bool`, `constant_score`, `dis_max`, `function_score`'s query and `nested`.
/// A node anywhere else is refused when the tree is built.
fn visit<'q>(q: &'q Query, scope: Option<&'q str>, f: &mut dyn FnMut(&'q Knn, Option<&'q str>)) {
    match q {
        Query::Named(n) => visit(&n.query, scope, f),
        Query::Bool(b) => {
            for c in b
                .must
                .iter()
                .chain(&b.should)
                .chain(&b.must_not)
                .chain(&b.filter)
            {
                visit(c, scope, f);
            }
        }
        Query::More(m) => match m.as_ref() {
            More::Knn(k) => f(k, scope),
            More::ConstantScore { filter, .. } => visit(filter, scope, f),
            More::DisMax { queries, .. } => queries.iter().for_each(|q| visit(q, scope, f)),
            More::FunctionScore(fs, _) => {
                if let Some(q) = &fs.query {
                    visit(q, scope, f);
                }
            }
            More::Nested(n, _) => visit(&n.query, Some(&n.path), f),
            _ => {}
        },
        _ => {}
    }
}

/// Every top-k `knn` node of `query`, run before the tree is built.
pub fn nodes(query: &Query) -> Vec<&Knn> {
    // ALLOC: one entry a knn query, at most the query's clauses.
    let mut out = Vec::new();
    visit(query, None, &mut |k, _| {
        if matches!(k.mode, Mode::TopK(_)) {
            out.push(k);
        }
    });
    out
}

/// The `nested` path around each `knn` node that has one, by node.
fn scopes(query: &Query) -> HashMap<usize, String> {
    // ALLOC: one entry a knn query under a nested query, at most the query's clauses.
    let mut out = HashMap::new();
    visit(query, None, &mut |k, scope| {
        if let Some(path) = scope {
            // ALLOC: one path a knn query under a nested query.
            out.insert(std::ptr::from_ref(k).addr(), path.to_owned());
        }
    });
    out
}

/// Whether `query` holds a `knn` query of either mode where a search reaches
/// one: the places [`nodes`] looks. A search with one reads vectors, so the
/// vector files are brought in before it starts.
pub fn any(query: &Query) -> bool {
    let mut found = false;
    visit(query, None, &mut |_, _| found = true);
    found
}

fn engine(e: impl std::fmt::Display) -> Failure {
    // ALLOC: error path; one message.
    Failure::plain("illegal_state_exception", e.to_string())
}

fn illegal(reason: String) -> Failure {
    Failure::plain("illegal_argument_exception", reason)
}

/// Whether `knn` names a field `fieldMapper` does not find and asked to
/// ignore that: it then matches nothing and is not checked further. A
/// missing field read as text is found, so it is not ignored.
fn ignored(knn: &Knn, cx: &QueryContext<'_>) -> bool {
    knn.ignore_unmapped && matches!(cx.field(&knn.field), Ok(None))
}

/// A query that matches no document.
fn nothing(bases: &[i32]) -> Clause {
    // ALLOC: one box a knn query.
    Clause::Extended(Box::new(ExtendedQuery::DocAndScore(DocAndScoreQuery::new(
        Vec::new(),
        bases,
    ))))
}

/// Checks `knn` against the mapping, as the plugin's `KNNQueryBuilder.doToQuery`.
fn check(knn: &Knn, cx: &QueryContext<'_>, scope: Option<&str>) -> Result<KnnField, Failure> {
    let field_name = cx.mapping.alias_target(&knn.field).unwrap_or(&knn.field);
    let field = match cx.mapping.get(field_name).and_then(|f| f.knn) {
        Some(field) => field,
        // ALLOC: error path; one message.
        None => {
            return Err(illegal(format!(
                "Field '{}' is not knn_vector type.",
                knn.field
            )));
        }
    };
    let (field, nlist) = match cx.mapping.model_of(field_name) {
        Some(id) => {
            let (field, nlist) = model_field(id)?;
            check_model_query(
                knn,
                scope.is_some() && cx.mapping.nested_parent(field_name).is_some(),
            )?;
            (field, Some(nlist))
        }
        None => (field, None),
    };
    exact::check_storage(knn, field)?;
    traversal::check_extended(knn, scope, cx, field)?;
    let dimension = field.dimension;
    // A binary field's dimension counts bits; each component of its vectors is eight.
    let width = if field.binary { 8 } else { 1 };
    let given = knn.vector.len().saturating_mul(width);
    if usize::try_from(dimension).ok() != Some(given) {
        // ALLOC: error path; one message.
        return Err(illegal(format!(
            "Query vector has invalid dimension: {given}. Dimension should be: {dimension}"
        )));
    }
    if field.byte {
        byte::check_query(knn, field.binary)?;
    }
    if field.binary && !matches!(knn.mode, Mode::TopK(_)) {
        // ALLOC: error path; one message.
        return Err(Failure::plain(
            "unsupported_operation_exception",
            format!(
                "Radial search is not supported for this configuration: engine={}, \
                 data_type=BINARY, method=hnsw, compression=1x",
                field.engine.name()
            ),
        ));
    }
    if byte::half_float_out_of_range(knn, field) {
        let message = "[data_type] field was set as [half_float] in index mapping. But, KNN \
                       vector values are not within in the FP16 range [-65504, 65504]";
        // ALLOC: error path; one message.
        return Err(illegal(message.to_owned()));
    }
    if let Some(method) = &knn.method_parameters {
        match nlist {
            Some(nlist) => check_model_method(method, nlist, mode_name(&knn.mode))?,
            None if field.engine == Engine::Extended => {
                native_params::check(knn, method, field)?;
            }
            None => check_method(knn, method, field.engine)?,
        }
    }
    // `expand_nested_docs` is the nested form of the query: a nested field
    // searched inside the `nested` query that parents it.
    if knn.expand_nested_docs
        && !(scope.is_some() && cx.mapping.nested_parent(field_name).is_some())
    {
        return Err(illegal(
            // ALLOC: error path; one message.
            "Invalid value provided for the [expand_nested_docs] field. [expand_nested_docs] is \
             only supported with a nested field."
                .to_owned(),
        ));
    }
    Ok(field)
}

/// `method_parameters` against an `hnsw` field: only `ef_search`, and on a
/// Lucene field only for a top-k search (`LuceneHNSWSearchContext`).
fn check_method(knn: &Knn, method: &MethodParameters, engine: Engine) -> Result<(), Failure> {
    let radial = !matches!(knn.mode, Mode::TopK(_));
    // ALLOC: error path; at most two names.
    let mut unknown = Vec::new();
    if radial && engine == Engine::Lucene && method.ef_search.is_some() {
        unknown.push("ef_search");
    }
    if method.nprobes.is_some() {
        unknown.push("nprobes");
    }
    let [only] = unknown.as_slice() else {
        if unknown.is_empty() {
            return Ok(());
        }
        return Err(Failure::plain(
            "illegal_argument_exception",
            "several unknown [knn] method parameters are not supported by this node yet",
        ));
    };
    let mode = mode_name(&knn.mode);
    // ALLOC: error path; one message.
    Err(illegal(format!(
        "Parameters not valid for [{}]:[hnsw]:[{mode}] combination: [Validation Failed: 1: \
         Unknown parameter '{only}' found;]",
        engine.name()
    )))
}

/// Runs the `knn` queries of `query`, if it has any, over `shard`'s segments:
/// their answers and, when one is a top-k query, the segments, opened once
/// for the search to reuse. A top-k `knn` query is the best `k` of the whole
/// shard, so it is computed before the query tree is built; a radial one
/// only needs the `nested` path around it. `named_scores`: named queries
/// are scored on their own, so a `percolate` under one gives its scores.
pub fn prepare<'s, S: crate::ShardKind>(
    shard: &'s crate::SearchShard<S>,
    query: Option<&Query>,
    cx: &QueryContext<'_>,
    named_scores: bool,
) -> Result<
    Option<(
        KnnResults,
        Option<lucene_search::directory_reader::OpenedSegments<'s>>,
    )>,
    Failure,
> {
    prepare_at_effort(
        shard,
        query,
        cx,
        named_scores,
        index_effort(shard.meta.settings()).into(),
    )
}

pub(crate) fn prepare_at_effort<'s, S: crate::ShardKind>(
    shard: &'s crate::SearchShard<S>,
    query: Option<&Query>,
    cx: &QueryContext<'_>,
    named_scores: bool,
    index_effort: SearchEffort,
) -> Result<
    Option<(
        KnnResults,
        Option<lucene_search::directory_reader::OpenedSegments<'s>>,
    )>,
    Failure,
> {
    let nodes = query.map(self::nodes).unwrap_or_default();
    let scopes = query.map(self::scopes).unwrap_or_default();
    if let Some(query) = query {
        traversal::validate(query, cx)?;
    }
    traversal::require_disk_staging(&nodes, cx.mapping, S::stages_disk_hnsw(&shard.directory))?;
    let residency = query
        .map(|query| effort::hold(query, &nodes, shard, index_effort))
        .transpose()?
        .flatten();
    if residency.is_none() && query.is_some_and(|q| traversal::uses_legacy_warm(q, cx)) {
        crate::vector_warm::warm(shard);
    }
    let percolates = query
        .map(|q| crate::percolate::nodes(q, named_scores))
        .unwrap_or_default();
    if nodes.is_empty() && percolates.is_empty() {
        return Ok((!scopes.is_empty()).then(|| {
            (
                KnnResults {
                    scopes,
                    ..KnnResults::default()
                },
                None,
            )
        }));
    }
    let mut segments = shard.reader.open_segments().map_err(engine)?;
    if nodes.iter().any(|k| k.filter.is_some()) {
        segments.open_points().map_err(engine)?;
    }
    let open = segments.as_open_segments();
    let mut results = run_with_index_effort(&nodes, &open, cx, scopes, index_effort)?;
    results._residency = residency;
    crate::percolate::run(shard, &open, &percolates, cx, &mut results)?;
    drop(open);
    Ok(Some((results, Some(segments))))
}

/// Runs each of `nodes` over `segments`; `scopes` holds the `nested` path
/// around the nodes that have one.
pub fn run(
    nodes: &[&Knn],
    segments: &[OpenSegment<'_>],
    cx: &QueryContext<'_>,
    scopes: HashMap<usize, String>,
) -> Result<KnnResults, Failure> {
    run_with_index_effort(nodes, segments, cx, scopes, None.into())
}

fn run_with_index_effort(
    nodes: &[&Knn],
    segments: &[OpenSegment<'_>],
    cx: &QueryContext<'_>,
    scopes: HashMap<usize, String>,
    index_effort: SearchEffort,
) -> Result<KnnResults, Failure> {
    let mut results = KnnResults {
        scopes,
        ..KnnResults::default()
    };
    // ALLOC: one entry a segment.
    let bases: Vec<i32> = segments.iter().map(|s| s.doc_base).collect();
    for knn in nodes {
        let Mode::TopK(k) = knn.mode else {
            continue;
        };
        let addr = std::ptr::from_ref(*knn).addr();
        if ignored(knn, cx) {
            results.by_node.insert(addr, nothing(&bases));
            continue;
        }
        let scope = results.scopes.get(&addr).map(String::as_str);
        let field = check(knn, cx, scope)?;
        let candidates =
            native_params::beam(knn, field, effort::candidates(knn, k, field, index_effort));
        let options = native_params::options(knn, field);
        stats::record(knn.mode, knn.filter.is_some());
        let target = byte::target_of(knn, cx);
        // A nested field inside the `nested` query that parents it ranks the
        // best child of each parent.
        let nested = scope.filter(|_| cx.mapping.nested_parent(&knn.field).is_some());
        let hits = match nested {
            Some(path) => {
                let parents = nested::Parents::of(cx.mapping, path);
                let filter = match &knn.filter {
                    Some(f) => Some(parents.children_of(build(f, cx)?)),
                    None => None,
                };
                knn_top_hits_options(
                    segments,
                    &knn.field,
                    &target,
                    k,
                    candidates,
                    filter.as_ref(),
                    Some((parents.producer(), knn.expand_nested_docs)),
                    options,
                )
            }
            None => {
                let filter = match &knn.filter {
                    Some(f) => Some(build(f, cx)?),
                    None => None,
                };
                // A model field's `nprobes`; 0 lets each segment probe what it calibrated.
                let nprobes =
                    native_params::nprobes(knn, field, cx.mapping.model_of(&knn.field).is_some());
                knn_top_hits_options(
                    segments,
                    &knn.field,
                    &target,
                    k,
                    candidates,
                    filter.as_ref(),
                    None,
                    options.with_ivf_nprobes(nprobes),
                )
            }
        }
        .map_err(engine)?;
        // ALLOC: one entry a hit, at most k.
        let pairs = hits.into_iter().map(|h| (h.doc_id, h.score)).collect();
        let query = DocAndScoreQuery::new(pairs, &bases);
        results.by_node.insert(
            addr,
            // ALLOC: one box a knn query.
            Clause::Extended(Box::new(ExtendedQuery::DocAndScore(query))),
        );
    }
    Ok(results)
}

#[cfg(test)]
mod engine_tests;
#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod options_tests;
#[cfg(test)]
mod sample_tests;
#[cfg(test)]
mod stats_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod unmapped_tests;
