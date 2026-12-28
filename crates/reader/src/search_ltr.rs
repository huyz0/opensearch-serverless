//! An `sltr` rescore on one shard: the learning to rank plugin's
//! `LtrRescorer` over a stored model.
//!
//! Each feature's template renders with the query's `params`, parses as a
//! query and is scored against the window's hits. The evaluator handles
//! missing features and its result combines with the first-pass score.

use crate::IndexInfo as _;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::ShardKind;
use lucene_search::collector::{TotalHits, TotalHitsRelation};
use lucene_search::function::valuesource::{QueryValueSource, SumFloatFunction};
use lucene_search::function::{FunctionQuery, ValueSource};
use lucene_search::rescorer::{QueryRescoreMode, QueryRescorer, Rescorer as _};
use lucene_search::top_docs::{ShardScoreDoc, TopDocs};
use lucene_search::values_source::ValuesContext;
use lucene_search::{BooleanQuery, Clause, ConstantScoreQuery};

use crate::SearchShard;
use crate::dsl::queries::sltr::Sltr;
use crate::dsl::query::parse_inner;
use crate::dsl::rescore::Rescorer;
use crate::failure::Failure;
use crate::ltr::derived::Derived;
use crate::ltr::models::{
    Charge, Feature, FeatureSet, Language, Models, ResolveError, Resolved, installed,
};
use crate::lucene_query::{QueryContext, shard_failure, to_lucene};
use crate::search::ShardError;

/// The most bytes a rendered feature template may take.
const RENDER_LIMIT: usize = 64 << 10;

type CachedSet = (Option<String>, String, Arc<FeatureSet>);

/// Reuses feature-set reads and holds query memory for one shard search.
#[derive(Debug, Default)]
pub(crate) struct LtrSets {
    sets: Mutex<Vec<CachedSet>>,
    charges: Mutex<Vec<Charge>>,
}

/// The feature-set query behavior available to a query builder.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum LtrScope<'a> {
    #[default]
    Unresolved,
    Shard(&'a LtrSets),
    Template,
}

impl LtrSets {
    pub(crate) fn resolve(
        &self,
        models: &dyn Models,
        store: Option<&str>,
        name: &str,
    ) -> Result<Arc<FeatureSet>, ResolveError> {
        let mut sets = self
            .sets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, _, set)) = sets
            .iter()
            .find(|(s, n, _)| s.as_deref() == store && n == name)
        {
            return Ok(Arc::clone(set));
        }
        let set = models.feature_set(store, name)?;
        let bytes = 128usize
            .saturating_add(store.map_or(0, str::len))
            .saturating_add(name.len());
        self.hold(models, bytes)?;
        // ALLOC: the two keys and one shared reference, reserved above.
        sets.push((store.map(str::to_owned), name.to_owned(), Arc::clone(&set)));
        Ok(set)
    }

    fn hold(&self, models: &dyn Models, bytes: usize) -> Result<(), ResolveError> {
        if let Some(charge) = models.reserve_query(bytes.saturating_add(128))? {
            // ALLOC: one guard slot, charged with its reservation.
            self.charges
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(charge);
        }
        Ok(())
    }
}

pub(crate) fn resolve_failure(e: ResolveError) -> Failure {
    match e {
        ResolveError::NotFound(reason) => {
            Failure::opensearch("resource_not_found_exception", reason)
        }
        ResolveError::TooBig(reason) => Failure::opensearch("circuit_breaking_exception", reason),
        ResolveError::Failed(reason) => Failure::opensearch("ltr_store_failure", reason),
    }
}

/// Stock uses a sum ranker for bare feature sets, including zero when no feature matches.
pub(crate) fn feature_set_clause(q: &Sltr, cx: &QueryContext<'_>) -> Result<Clause, Failure> {
    let sets = match cx.shard.map_or(LtrScope::Unresolved, |s| s.ltr) {
        LtrScope::Unresolved => return Ok(zero_feature_score(cx)),
        LtrScope::Shard(sets) => sets,
        LtrScope::Template => {
            return Err(crate::lucene_query::unsupported(
                "a feature-set [sltr] query inside a feature template",
            ));
        }
    };
    let name = q.featureset.as_deref().unwrap_or_default();
    let models = installed().ok_or_else(|| {
        Failure::opensearch(
            "illegal_argument_exception",
            "an [sltr] query needs serverless.ltr.enabled on this node",
        )
    })?;
    let set = sets
        .resolve(models.as_ref(), q.store.as_deref(), name)
        .map_err(resolve_failure)?;
    if set.features.iter().any(|f| f.is_derived()) {
        return Err(crate::lucene_query::unsupported(
            "a derived_expression feature in a feature-set [sltr] query",
        ));
    }
    let queries = feature_queries(&set.features, (q, name), cx, Some((sets, models.as_ref())))?;
    let sources: Vec<Arc<dyn ValueSource>> = queries
        .into_iter()
        .flatten()
        // ALLOC: one source and rewritten query per active feature, reserved above.
        .map(|q| Arc::new(QueryValueSource::new(q, 0.0)) as Arc<dyn ValueSource>)
        .collect();
    if sources.is_empty() {
        return Ok(zero_feature_score(cx));
    }
    // SumFloatFunction adds feature scores in order with stock's float rounding.
    Ok(FunctionQuery::new(Arc::new(SumFloatFunction::new(sources))).into())
}

pub(crate) fn zero_feature_score(cx: &QueryContext<'_>) -> Clause {
    // ALLOC: one placeholder clause for validation or a feature set with no active queries.
    Clause::ConstantScore(Box::new(ConstantScoreQuery::new(
        crate::lucene_query::match_all(cx),
        0.0,
    )))
}

/// One rescorer, its model resolved and its feature queries built.
pub(crate) struct Built {
    window: usize,
    query_weight: f32,
    rescore_query_weight: f32,
    mode: QueryRescoreMode,
    model: Arc<Resolved>,
    /// One per feature of the set; `None` for one not active or derived.
    queries: Vec<Option<BooleanQuery>>,
    /// One per feature of the set; `Some` for an active derived feature.
    derived: Vec<Option<Derived>>,
}

fn refused(status: u16, kind: &'static str, reason: String) -> ShardError {
    ShardError {
        status,
        failure: Failure::plain(kind, reason),
    }
}

fn bad(reason: String) -> ShardError {
    refused(400, "illegal_argument_exception", reason)
}

/// Resolves the model and builds the feature queries of `r`'s `sltr`.
pub(crate) fn build<S: ShardKind>(
    r: &Rescorer,
    q: &Sltr,
    cx: &QueryContext<'_>,
    shard: &SearchShard<S>,
    index: &str,
) -> Result<Built, ShardError> {
    if q.featureset.is_some() {
        return Err(bad(
            // ALLOC: error path; one message.
            "an [sltr] rescore needs a [model], not a [featureset]".to_owned(),
        ));
    }
    let Some(models) = installed() else {
        return Err(bad(
            // ALLOC: error path; one message.
            "an [sltr] query needs serverless.ltr.enabled on this node".to_owned(),
        ));
    };
    if r.window > models.max_window() {
        // ALLOC: one message or window copy a request, bounded by the request's window.
        return Err(bad(format!(
            // ALLOC: error path; one message.
            "the window [{}] of an [sltr] rescore is over serverless.ltr.max_window [{}]",
            r.window,
            models.max_window()
        )));
    }
    let model = models
        .resolve(q.store.as_deref(), &q.model)
        .map_err(|e| match e {
            ResolveError::NotFound(m) => refused(404, "resource_not_found_exception", m),
            ResolveError::TooBig(m) => refused(429, "circuit_breaking_exception", m),
            ResolveError::Failed(m) => refused(500, "ltr_store_failure", m),
        })?;
    let queries = feature_queries(&model.features, (q, &q.model), cx, None)
        .map_err(|f| ShardError::of_query(shard_failure(f, index, shard.meta.uuid())))?;
    let derived = derived_features(&model.features, q)
        .map_err(|f| ShardError::of_query(shard_failure(f, index, shard.meta.uuid())))?;
    Ok(Built {
        window: r.window,
        query_weight: r.query_weight,
        rescore_query_weight: r.rescore_query_weight,
        mode: r.mode,
        model,
        queries,
        derived,
    })
}

/// The query of each of `features` rendered with `q`'s params and built;
/// `None` for one `q` does not activate. `what` names the model or feature
/// set for a message.
pub(crate) fn feature_queries(
    features: &[Feature],
    (q, what): (&Sltr, &str),
    cx: &QueryContext<'_>,
    reserve: Option<(&LtrSets, &dyn Models)>,
) -> Result<Vec<Option<BooleanQuery>>, Failure> {
    let bad = |reason| Failure::opensearch("illegal_argument_exception", reason);
    if let Some(active) = &q.active_features
        && let Some(unknown) = active
            .iter()
            .find(|a| !features.iter().any(|f| &f.name == *a))
    {
        // ALLOC: one message or window copy a request, bounded by the request's window.
        return Err(bad(format!(
            // ALLOC: error path; one message.
            "unknown feature [{unknown}] in active_features of [{what}]"
        )));
    }
    if let Some((sets, models)) = reserve {
        let entry = std::mem::size_of::<Option<BooleanQuery>>()
            .saturating_add(std::mem::size_of::<BooleanQuery>().saturating_mul(2))
            .saturating_add(std::mem::size_of::<QueryValueSource>())
            .saturating_add(128);
        sets.hold(
            models,
            features.len().saturating_mul(entry).saturating_add(512),
        )
        .map_err(resolve_failure)?;
    }
    // Feature templates cannot recursively resolve another feature set.
    let mut template_context = *cx;
    if let Some(shard) = &mut template_context.shard {
        shard.ltr = LtrScope::Template;
    }
    // ALLOC: one entry a feature of the set, at most MAX_FEATURES.
    let mut queries = Vec::with_capacity(features.len());
    for feature in features {
        let active = q
            .active_features
            .as_ref()
            .is_none_or(|a| a.is_empty() || a.contains(&feature.name));
        if !active || feature.is_derived() {
            queries.push(None);
            continue;
        }
        if let Some(missing) = feature.params.iter().find(|n| q.params.get(n).is_none()) {
            // ALLOC: one message or window copy a request, bounded by the request's window.
            return Err(bad(format!(
                // ALLOC: error path; one message.
                "missing required param [{missing}] for feature [{}]",
                feature.name
            )));
        }
        let _scratch = if let Some((_, models)) = reserve {
            let bytes = feature
                .template
                .len()
                .saturating_mul(32)
                .saturating_add(RENDER_LIMIT.saturating_mul(34))
                .saturating_add(crate::ltr::parse_tokenizer_bytes());
            models.reserve_query(bytes).map_err(resolve_failure)?
        } else {
            None
        };
        let text = if feature.language == Language::Script {
            crate::ltr::script_feature::query_text(&feature.template, &feature.params, &q.params)
                // ALLOC: error path; one message.
                .map_err(|e| bad(format!("feature [{}]: {e}", feature.name)))?
        } else {
            crate::template::render(&feature.template, &q.params, RENDER_LIMIT)
                // ALLOC: one message or window copy a request, bounded by the request's window.
                .map_err(|e| bad(format!("feature [{}] does not render: {e:?}", feature.name)))?
        };
        let rec = crate::ltr::json::record(&text)
            // ALLOC: one message or window copy a request, bounded by the request's window.
            .map_err(|e| bad(format!("feature [{}] is not a query: {e}", feature.name)))?;
        if let Some((sets, models)) = reserve {
            sets.hold(models, text.len().saturating_mul(128).saturating_add(512))
                .map_err(resolve_failure)?;
        }
        let mut p = rec.parser();
        let parsed = parse_inner(&mut p).map_err(|e| e.into_failure())?;
        let built = to_lucene(&parsed, &template_context)?;
        if lucene_search::join::has_late_joins(&built) {
            return Err(crate::lucene_query::unsupported(
                "a parent/child join inside an [sltr] feature template",
            ));
        }
        queries.push(Some(built));
    }
    Ok(queries)
}

impl Built {
    /// Whether a feature query needs the points open.
    pub(crate) fn has_points(&self) -> bool {
        self.queries.iter().flatten().any(crate::search::has_points)
    }

    /// The window of this rescorer.
    pub(crate) fn window(&self) -> usize {
        self.window
    }

    /// Rescores `hits`, best first, in place.
    pub(crate) fn apply(
        &self,
        ctx: &ValuesContext<'_>,
        hits: &mut [ShardScoreDoc],
    ) -> Result<(), ShardError> {
        let top = hits.len().min(self.window);
        if top == 0 {
            return Ok(());
        }
        let mut vectors = vectors(
            ctx,
            hits.get(..top).unwrap_or_default(),
            &self.queries,
            &self.derived,
        )?;
        let width = self.queries.len();
        for (i, hit) in hits.iter_mut().take(top).enumerate() {
            let seen = vectors
                .get_mut(i.saturating_mul(width)..i.saturating_add(1).saturating_mul(width))
                .unwrap_or_default();
            let model = self.model.rescore(seen);
            hit.score = self.mode.combine(
                hit.score * self.query_weight,
                model * self.rescore_query_weight,
            );
        }
        for hit in hits.iter_mut().skip(top) {
            hit.score *= self.query_weight;
        }
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.doc.cmp(&b.doc)));
        Ok(())
    }
}

/// Each feature's score of each of `window`'s hits, a hit's row after a
/// hit's row; NaN where a feature is not active or did not match.
pub(crate) fn vectors(
    ctx: &ValuesContext<'_>,
    window: &[ShardScoreDoc],
    queries: &[Option<BooleanQuery>],
    derived: &[Option<Derived>],
) -> Result<Vec<f32>, ShardError> {
    let top = window.len();
    let first_pass = TopDocs {
        total_hits: TotalHits {
            value: 0,
            relation: TotalHitsRelation::EqualTo,
        },
        // ALLOC: one copy of the window, once.
        score_docs: window.to_vec(),
    };
    // ALLOC: one entry a hit of the window, at most the window.
    let slot: HashMap<i32, usize> = window.iter().enumerate().map(|(i, h)| (h.doc, i)).collect();
    let width = queries.len();
    // ALLOC: one vector of the window's hits times the features.
    let mut out = vec![f32::NAN; top.saturating_mul(width)];
    for (f, query) in queries.iter().enumerate() {
        let Some(query) = query else { continue };
        let rescorer = QueryRescorer::new(
            query.clone(),
            // ALLOC: one closure a feature.
            Arc::new(
                |_first: f32, matches: bool, second: f32| {
                    if matches { second } else { f32::NAN }
                },
            ),
        );
        let scored = rescorer
            .rescore(ctx, &first_pass, top)
            .map_err(ShardError::engine)?;
        for hit in scored.score_docs {
            if let Some(&i) = slot.get(&hit.doc)
                && let Some(v) = out.get_mut(i.saturating_mul(width).saturating_add(f))
            {
                *v = hit.score;
            }
        }
    }
    // Derived features read the row as the queries filled it, in set order.
    for (f, derived) in derived.iter().enumerate() {
        let Some(derived) = derived else { continue };
        for hit in 0..top {
            let start = hit.saturating_mul(width);
            let value = out
                .get(start..start.saturating_add(width))
                .map_or(0.0, |row| derived.eval(row));
            if let Some(slot) = out.get_mut(start.saturating_add(f)) {
                *slot = value;
            }
        }
    }
    Ok(out)
}

/// The bound expression of each active derived feature of `features`.
pub(crate) fn derived_features(
    features: &[Feature],
    q: &Sltr,
) -> Result<Vec<Option<Derived>>, Failure> {
    // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
    let names: Vec<&str> = features.iter().map(|f| f.name.as_str()).collect();
    // ALLOC: one entry a feature of the set, at most MAX_FEATURES.
    let mut out = Vec::with_capacity(features.len());
    for feature in features {
        let active = q
            .active_features
            .as_ref()
            .is_none_or(|a| a.is_empty() || a.contains(&feature.name));
        if feature.is_derived() && active {
            let bound = Derived::bind(&feature.template, &names, &q.params).map_err(|reason| {
                // ALLOC: error path; one message.
                Failure::opensearch(
                    "illegal_argument_exception",
                    format!("feature [{}]: {reason}", feature.name),
                )
            })?;
            out.push(Some(bound));
        } else {
            out.push(None);
        }
    }
    Ok(out)
}
