//! `ext.ltr_log` on one shard: the learning to rank plugin's
//! `LoggingFetchSubPhase`. Each log names an `sltr` query (by `_name`, or by
//! the position of a rescore); its features are scored against every hit of
//! the page and written under `fields._ltrlog`.

use crate::IndexInfo as _;
use std::collections::HashMap;
use std::sync::Arc;

use crate::ShardKind;
use lucene_search::BooleanQuery;
use lucene_search::field_norms::FieldNorms;
use lucene_search::index_searcher::IndexSearcher;
use lucene_search::multi_segment::OpenSegment;
use lucene_search::top_docs::ShardScoreDoc;
use lucene_search::values_source::ValuesContext;

use crate::SearchShard;
use crate::dsl::SearchSource;
use crate::dsl::ltr_log::LogSpec;
use crate::dsl::queries::More;
use crate::dsl::queries::sltr::Sltr;
use crate::dsl::query::Query;
use crate::failure::Failure;
use crate::fetch::docvalue_fields::{HitField, ValueKind};
use crate::ltr::derived::Derived;
use crate::ltr::models::{Feature, FeatureSet, ResolveError, Resolved, installed};
use crate::lucene_query::{QueryContext, shard_failure};
use crate::search::{Hit, ShardError};
use crate::search_ltr::{LtrScope, derived_features, feature_queries, vectors};

/// One log's feature values for every hit of the page.
#[derive(Clone, Debug, PartialEq)]
pub struct LogRows {
    /// The log's name.
    pub name: String,
    /// The features, in the set's order.
    pub features: Vec<String>,
    /// For each hit's global document id, a value a feature; NaN for none.
    pub rows: HashMap<i32, Vec<f32>>,
}

/// What `_ltrlog` is written from.
#[derive(Clone, Debug, PartialEq)]
pub struct LtrLogged {
    /// The logs, in the request's order.
    pub logs: Vec<LogRows>,
}

/// One log, its features resolved and their queries built.
struct One {
    name: String,
    names: Vec<String>,
    queries: Vec<Option<BooleanQuery>>,
    derived: Vec<Option<Derived>>,
    missing_as_zero: bool,
}

/// A search's logs.
pub(crate) struct Plan {
    logs: Vec<One>,
}

fn bad(reason: String) -> ShardError {
    ShardError::bad_request(Failure::plain("illegal_argument_exception", reason))
}

fn spec_sltr<'q>(spec: &LogSpec, source: &'q SearchSource) -> Result<&'q Sltr, ShardError> {
    if let Some(name) = &spec.named_query {
        return source
            .query
            .as_ref()
            .and_then(|q| {
                crate::search_named::collect(q)
                    .into_iter()
                    .find_map(|(label, query)| {
                        if label == name
                            && let Query::More(m) = query
                            && let More::Sltr(s) = &**m
                        {
                            return Some(s.as_ref());
                        }
                        None
                    })
            })
            // ALLOC: error path; one message.
            .ok_or_else(|| bad(format!("No query named [{name}] found")));
    }
    let at = spec.rescore_index.unwrap_or(0);
    match source.rescore.get(at).map(|r| &r.query) {
        Some(Query::More(m)) => match m.as_ref() {
            More::Sltr(s) => Ok(s),
            // ALLOC: error path; one message.
            _ => Err(bad(format!("The rescore [{at}] is not an [sltr] query"))),
        },
        // ALLOC: error path; one message.
        _ => Err(bad(format!("No rescore at [rescore_index] [{at}]"))),
    }
}

enum Features {
    Set(Arc<FeatureSet>),
    Model(Arc<Resolved>),
}

impl Features {
    fn as_slice(&self) -> &[Feature] {
        match self {
            Self::Set(set) => &set.features,
            Self::Model(model) => &model.features,
        }
    }
}

fn features_of(q: &Sltr, cx: &QueryContext<'_>) -> Result<Features, ShardError> {
    let Some(models) = installed() else {
        return Err(bad(
            // ALLOC: error path; one message.
            "an [sltr] query needs serverless.ltr.enabled on this node".to_owned(),
        ));
    };
    let fail = |e: ResolveError| match e {
        ResolveError::NotFound(m) => ShardError {
            status: 404,
            failure: Failure::plain("resource_not_found_exception", m),
        },
        ResolveError::TooBig(m) => ShardError {
            status: 429,
            failure: Failure::plain("circuit_breaking_exception", m),
        },
        ResolveError::Failed(m) => ShardError {
            status: 500,
            failure: Failure::plain("ltr_store_failure", m),
        },
    };
    let store = q.store.as_deref();
    if let Some(set) = &q.featureset {
        return match cx.shard.map(|s| s.ltr) {
            Some(LtrScope::Shard(sets)) => sets.resolve(models.as_ref(), store, set),
            _ => models.feature_set(store, set),
        }
        .map(Features::Set)
        .map_err(fail);
    }
    models
        .resolve(store, &q.model)
        .map(Features::Model)
        .map_err(fail)
}

/// Each log's features and queries; none for a search with no `ltr_log`.
pub(crate) fn plan<S: ShardKind>(
    source: &SearchSource,
    cx: &QueryContext<'_>,
    shard: &SearchShard<S>,
    index: &str,
) -> Result<Plan, ShardError> {
    if source.ltr_log.is_empty() {
        // ALLOC: empty.
        return Ok(Plan { logs: Vec::new() });
    }
    // ALLOC: one entry a log, at most MAX_LOGS.
    let mut logs = Vec::with_capacity(source.ltr_log.len());
    for spec in &source.ltr_log {
        let q = spec_sltr(spec, source)?;
        let features = features_of(q, cx)?;
        let what = q.featureset.as_deref().unwrap_or(&q.model);
        let queries = feature_queries(features.as_slice(), (q, what), cx, None)
            .map_err(|f| ShardError::of_query(shard_failure(f, index, shard.meta.uuid())))?;
        let derived = derived_features(features.as_slice(), q)
            .map_err(|f| ShardError::of_query(shard_failure(f, index, shard.meta.uuid())))?;
        logs.push(One {
            // ALLOC: one name a log.
            name: spec.name.clone(),
            names: features.as_slice().iter().map(|f| f.name.clone()).collect(),
            queries,
            derived,
            missing_as_zero: spec.missing_as_zero,
        });
    }
    Ok(Plan { logs })
}

impl Plan {
    /// Whether a feature query needs the points open.
    pub(crate) fn has_points(&self) -> bool {
        self.logs
            .iter()
            .any(|l| l.queries.iter().flatten().any(crate::search::has_points))
    }

    /// The text fields the feature queries score, whose norms they read.
    pub(crate) fn scored_fields(&self) -> Vec<String> {
        // ALLOC: one name a scored field, bounded by the feature queries.
        let mut out: Vec<String> = Vec::new();
        for q in self.logs.iter().flat_map(|l| l.queries.iter().flatten()) {
            for f in crate::search::scored_fields(q) {
                if !out.contains(&f) {
                    out.push(f);
                }
            }
        }
        out
    }

    /// Adds `_ltrlog` to the fields of `hits`, whose page it scores.
    pub(crate) fn attach<S: ShardKind>(
        &self,
        shard: &SearchShard<S>,
        segments: &[OpenSegment<'_>],
        hits: &mut crate::search::Hits,
    ) -> Result<(), ShardError> {
        if self.logs.is_empty() {
            return Ok(());
        }
        let logged = self.fill(shard, segments, &hits.hits)?;
        hits.fields.push(HitField {
            // ALLOC: one name, once a search.
            name: "_ltrlog".to_owned(),
            kind: ValueKind::LtrLog,
            times: 1,
            script: None,
            source: None,
            // ALLOC: one box a search.
            ltr: Some(std::sync::Arc::new(logged)),
            slots: None,
        });
        Ok(())
    }

    /// Scores every feature of every log against `hits`.
    fn fill<S: ShardKind>(
        &self,
        shard: &SearchShard<S>,
        segments: &[OpenSegment<'_>],
        hits: &[Hit],
    ) -> Result<LtrLogged, ShardError> {
        let owned = shard
            .reader
            .field_norms_by_field(&self.scored_fields())
            .map_err(ShardError::engine)?;
        // ALLOC: one entry a segment.
        let norms: Vec<Option<&HashMap<String, FieldNorms<'_>>>> = owned.iter().map(Some).collect();
        let searcher = IndexSearcher::new(segments, &norms).map_err(ShardError::engine)?;
        let ctx = ValuesContext::new(&searcher);
        // ALLOC: one entry a hit of the page.
        let window: Vec<ShardScoreDoc> = hits
            .iter()
            .map(|h| ShardScoreDoc::new(h.doc, h.score.unwrap_or(0.0)))
            // ALLOC: one entry a feature, bounded by the set.
            .collect();
        // ALLOC: one entry a log, at most MAX_LOGS.
        let mut logs = Vec::with_capacity(self.logs.len());
        for log in &self.logs {
            let flat = vectors(&ctx, &window, &log.queries, &log.derived)?;
            let width = log.queries.len();
            // ALLOC: one row a hit of the page.
            let mut rows = HashMap::with_capacity(window.len());
            for (i, hit) in window.iter().enumerate() {
                let row = flat
                    .get(i.saturating_mul(width)..i.saturating_add(1).saturating_mul(width))
                    .unwrap_or_default()
                    .iter()
                    .map(|v| {
                        if v.is_nan() && log.missing_as_zero {
                            0.0
                        } else {
                            *v
                        }
                    })
                    // ALLOC: one value a feature.
                    .collect();
                rows.insert(hit.doc, row);
            }
            logs.push(LogRows {
                name: log.name.clone(),
                features: log.names.clone(),
                rows,
            });
        }
        Ok(LtrLogged { logs })
    }
}

/// Writes `"_ltrlog":[{"<log>":[{"name":..,"value":..},..]},..]` for the hit
/// with global document id `doc`: a feature with no value has its name only.
///
/// # Errors
///
/// An I/O error from `out`.
pub fn write(out: &mut dyn std::io::Write, logged: &LtrLogged, doc: i32) -> std::io::Result<()> {
    out.write_all(b"\"_ltrlog\":[")?;
    let mut first = true;
    for log in &logged.logs {
        let Some(row) = log.rows.get(&doc) else {
            continue;
        };
        out.write_all(if first { b"{" } else { b",{" })?;
        first = false;
        oss_rest::write_json_str(out, &log.name)?;
        out.write_all(b":[")?;
        for (i, (name, value)) in log.features.iter().zip(row).enumerate() {
            if i > 0 {
                out.write_all(b",")?;
            }
            out.write_all(b"{\"name\":")?;
            oss_rest::write_json_str(out, name)?;
            if !value.is_nan() {
                out.write_all(b",\"value\":")?;
                crate::response::write_java_float(out, *value)?;
            }
            out.write_all(b"}")?;
        }
        out.write_all(b"]}")?;
    }
    out.write_all(b"]")
}
