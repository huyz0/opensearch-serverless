//! A search body's `aggs`: `AggregatorFactories.parseAggregators` and the
//! `ObjectParser` of each served metric's builder
//! (`ValuesSourceAggregationBuilder.declareFields`), at OpenSearch 3.10.0.
//!
//! Every aggregation type OpenSearch registers but this node does not serve
//! is refused as not supported yet; a type it does not know fails as it
//! fails there ("Unknown aggregation type [..]"). Of a metric's keys,
//! `field` and each metric's own options are served.

use crate::aggs::bucket::parse_arms::parse_bucket;
pub(crate) use crate::aggs::metric::long_value::long_value;
use crate::aggs::metric::percentiles::parse_percentiles_body;
pub use crate::aggs::metric::registered::REGISTERED_AGGREGATIONS;
use crate::aggs::metric::sub_rules::{
    composite_sub, geo_under, grid_under, holds_subs, is_scalar, nests_under, significant_under,
};
use crate::aggs::metric::top_hits::parse_top_hits_body;
use crate::aggs::metric::{CardinalityOptions, Metric, MetricAgg, PercentilesOptions};
use crate::aggs::pipeline::parent_parse;
use crate::aggs::pipeline::parse as pipeline_parse;
use crate::aggs::pipeline::{PipelineAgg, PipelineKind};
use crate::dsl::error::{DslError, parsing_failure};
use crate::dsl::tokens::{Kind, Parser};

use super::{geo_parse, parse_body};
use crate::aggs::metric::scripted_metric;
use crate::dsl::values::suggest;
use crate::failure::Failure;

/// `parseAggregators(parser, 0)` with the parser on the `aggs` object's
/// start: the aggregations in the order given, none for an empty object.
pub fn parse_aggregations(p: &mut Parser<'_>) -> Result<Vec<MetricAgg>, DslError> {
    parse_aggregations_with_pipelines(p).map(|(aggs, _)| aggs)
}

/// [`parse_aggregations`], and the top-level sibling pipeline aggregations,
/// checked against the aggregations beside them.
pub fn parse_aggregations_with_pipelines(
    p: &mut Parser<'_>,
) -> Result<(Vec<MetricAgg>, Vec<PipelineAgg>), DslError> {
    parse_aggregations_with_meta(p).map(|(aggs, pipes, _)| (aggs, pipes))
}

/// The `meta` of each top-level aggregation that gave one, as `(name, JSON text)`.
pub type Metas = Vec<(String, String)>;

/// The `meta` found while parsing, and every aggregation name with whether
/// it gave one: the response looks a `meta` up by name, so a name used
/// twice must agree.
#[derive(Default)]
struct MetaSink {
    metas: Metas,
    names: Vec<(String, Option<String>)>,
    /// The names of the aggregations enclosing the one being parsed, outermost first.
    path: Vec<String>,
    /// The parent pipelines inside an aggregation below the top level, each
    /// with its host as the path of names joined by `>`; and the sibling
    /// pipelines below it, each with the aggregation whose buckets hold it.
    deep: Vec<PipelineAgg>,
    /// The sibling pipelines of the level being parsed, below the top level,
    /// until the level's aggregations are known to check them against.
    siblings: Vec<PipelineAgg>,
}

impl MetaSink {
    /// Refuses a name that two aggregations give different `meta` (or one
    /// gives and the other does not).
    fn check(&self) -> Result<(), DslError> {
        for (i, (name, meta)) in self.names.iter().enumerate() {
            if meta.is_some()
                && self
                    .names
                    .iter()
                    .skip(i.saturating_add(1))
                    .chain(self.names.iter().take(i))
                    .any(|(n, m)| n == name && m != meta)
            {
                // ALLOC: error path; one message.
                return Err(DslError::unsupported(&format!(
                    "a [meta] on [{name}] when another aggregation of that name has a different one"
                )));
            }
        }
        Ok(())
    }
}

/// [`parse_aggregations_with_pipelines`], and the `meta` the top-level
/// aggregations gave.
pub fn parse_aggregations_with_meta(
    p: &mut Parser<'_>,
) -> Result<(Vec<MetricAgg>, Vec<PipelineAgg>, Metas), DslError> {
    // ALLOC: one entry a pipeline aggregation, bounded by the body's recording.
    let mut pipes = Vec::new();
    let mut sink = MetaSink::default();
    let aggs = parse_level(p, 0, &mut pipes, &mut sink)?;
    pipeline_parse::validate(&aggs, &pipes)?;
    sink.check()?;
    pipes.append(&mut sink.deep);
    Ok((aggs, pipes, sink.metas))
}

/// The deepest an aggregation holding sub-aggregations may sit (the top level
/// is 0): four levels of aggregations.
const MAX_NESTING: usize = 3;

/// What one aggregation's definition held.
struct Definition {
    agg: Option<MetricAgg>,
    subs: Vec<MetricAgg>,
    /// The definition was a sibling pipeline aggregation, pushed to the sink.
    piped: bool,
    /// The parent pipeline aggregations among its `aggs`.
    parents: Vec<PipelineAgg>,
    /// The rendered `meta` it gave.
    meta: Option<String>,
}

fn parse_level(
    p: &mut Parser<'_>,
    level: usize,
    pipes: &mut Vec<PipelineAgg>,
    metas: &mut MetaSink,
) -> Result<Vec<MetricAgg>, DslError> {
    // Nesting past `MAX_NESTING` is refused once parsed; the parse itself
    // recurses a level at a time, so it is held to the depth limit first.
    crate::dsl::query::check_depth_of(p, "aggregations object")?;
    // ALLOC: one entry an aggregation, bounded by the body's recording.
    let mut aggs: Vec<MetricAgg> = Vec::new();
    let sibling_start = metas.siblings.len();
    loop {
        let token = p.next_token();
        match token {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {}
            Some(other) => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!(
                        "Unexpected token {} in [aggs]: aggregations definitions must start \
                         with the name of the aggregation.",
                        other.name()
                    ),
                ));
            }
        }
        let name = p.text();
        if name.is_empty() || name.contains(['[', ']', '>']) {
            return Err(DslError::parsing(
                p.location(),
                // ALLOC: error path; one message.
                format!(
                    "Invalid aggregation name [{name}]. Aggregation names can contain any \
                     character except '[', ']', and '>'"
                ),
            ));
        }
        let token = p.next_token();
        if token != Some(Kind::StartObject) {
            return Err(DslError::parsing(
                p.location(),
                // ALLOC: error path; one message.
                format!(
                    "Aggregation definition for [{name} starts with a [{}], expected a \
                     [START_OBJECT].",
                    token.map_or("null", Kind::name)
                ),
            ));
        }
        let definition = parse_definition(p, name, level, pipes, metas)?;
        if definition.meta.is_some() && definition.piped && level > 0 {
            // ALLOC: error path; one message.
            return Err(DslError::unsupported(&format!(
                "a [meta] on the pipeline aggregation [{name}]"
            )));
        }
        // ALLOC: one entry an aggregation, bounded by the body's recording.
        metas.names.push((name.to_owned(), definition.meta.clone()));
        if let Some(meta) = definition.meta.clone() {
            // ALLOC: one entry a `meta`, bounded by the body's recording.
            metas.metas.push((name.to_owned(), meta));
        }
        if definition.piped {
            continue;
        }
        let Some(agg) = definition.agg else {
            return Err(DslError::parsing(
                p.location(),
                // ALLOC: error path; one message.
                format!("Missing definition for aggregation [{name}]"),
            ));
        };
        let mut agg = agg;
        if !definition.subs.is_empty() {
            if !holds_subs(agg.metric) {
                return Err(sub_refusal(&agg, name));
            }
            if agg.metric == Metric::Composite
                && let Some(sub) = definition.subs.iter().find(|s| !composite_sub(s.metric))
            {
                // ALLOC: error path; one message.
                return Err(DslError::unsupported(&format!(
                    "a [{}] sub-aggregation of a [composite] aggregation",
                    sub.metric.name()
                )));
            }
            if matches!(agg.metric, Metric::Nested | Metric::ReverseNested)
                && let Some(sub) = scored_sub(&definition.subs)
            {
                // The engine reads no scores under a nested join.
                // ALLOC: error path; one message.
                return Err(DslError::unsupported(&format!(
                    "a [{}] sub-aggregation of a [{}] aggregation",
                    sub.metric.name(),
                    agg.metric.name()
                )));
            }
            if let Some(sub) = definition.subs.iter().find(|s| {
                !is_scalar(s.metric)
                    && !super::sketch_subs::is_sketch(s.metric)
                    && s.metric != Metric::WeightedAvg
                    && s.metric != Metric::Terms
                    && s.metric != Metric::TopHits
                    && !geo_under(s.metric, agg.metric)
                    && !grid_under(s.metric, agg.metric, level)
                    && !significant_under(s.metric, agg.metric, level)
                    && !nests_under(s.metric, agg.metric)
            }) {
                // ALLOC: error path; one message.
                return Err(DslError::unsupported(&format!(
                    "a [{}] sub-aggregation of a [{}] aggregation",
                    sub.metric.name(),
                    agg.metric.name()
                )));
            }
            if level >= MAX_NESTING {
                // ALLOC: error path; one message.
                return Err(DslError::unsupported(&format!(
                    "aggregations nested more than {MAX_NESTING} levels under [{name}]"
                )));
            }
            agg.subs = definition.subs;
        }
        if !definition.parents.is_empty() {
            if !holds_subs(agg.metric) {
                return Err(sub_refusal(&agg, name));
            }
            let mut parents = definition.parents;
            parent_parse::validate_parents(&agg, &mut parents)?;
            if level == 0 {
                pipes.extend(parents);
            } else {
                // Below the top level the host is named by the path to it.
                let mut host = metas.path.join(">");
                host.push('>');
                host.push_str(&agg.name);
                for pipe in &mut parents {
                    pipe.host = Some(host.clone()); // ALLOC: one name a pipeline.
                }
                metas.deep.extend(parents);
            }
        }
        if aggs.iter().any(|a| a.name == agg.name) {
            return Err(DslError::illegal(
                // ALLOC: error path; one message.
                format!("Two sibling aggregations cannot have the same name: [{name}]"),
            ));
        }
        aggs.push(agg);
    }
    if level > 0 && metas.siblings.len() > sibling_start {
        let mine = metas.siblings.split_off(sibling_start);
        metas
            .deep
            .extend(pipeline_parse::host_siblings(&aggs, mine, &metas.path)?);
    }
    Ok(aggs)
}

/// The first `top_hits` among `subs` or beneath them: the engine reads no
/// scores under a nested join.
fn scored_sub(subs: &[MetricAgg]) -> Option<&MetricAgg> {
    subs.iter().find_map(|s| {
        if s.metric == Metric::TopHits {
            Some(s)
        } else {
            scored_sub(&s.subs)
        }
    })
}

/// The refusal of sub-aggregations under `agg`, which holds none here.
fn sub_refusal(agg: &MetricAgg, name: &str) -> DslError {
    DslError::Failure(Failure::opensearch(
        "aggregation_initialization_exception",
        // ALLOC: error path; one message.
        format!(
            "Aggregator [{name}] of type [{}] cannot accept sub-aggregations",
            agg.metric.name()
        ),
    ))
}

/// One aggregation's object, the parser on its start.
fn parse_definition(
    p: &mut Parser<'_>,
    name: &str,
    level: usize,
    pipes: &mut Vec<PipelineAgg>,
    metas: &mut MetaSink,
) -> Result<Definition, DslError> {
    let mut definition = Definition {
        agg: None,
        // ALLOC: empty; the definition's `aggs` fill it.
        subs: Vec::new(),
        piped: false,
        // ALLOC: empty; the definition's `aggs` fill it.
        parents: Vec::new(),
        meta: None,
    };
    let mut subs_seen = false;
    loop {
        let token = p.next_token();
        match token {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {}
            Some(other) => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!(
                        "Expected [FIELD_NAME] under a [START_OBJECT], but got a [{}] in [{name}]",
                        other.name()
                    ),
                ));
            }
        }
        let key = p.text();
        let token = p.next_token();
        if token != Some(Kind::StartObject) {
            return Err(DslError::parsing(
                p.location(),
                // ALLOC: error path; one message.
                format!(
                    "Expected [START_OBJECT] under [{key}], but got a [{}] in [{name}]",
                    token.map_or("null", Kind::name)
                ),
            ));
        }
        match key {
            "meta" => {
                definition.meta = Some(super::meta::parse_meta(p)?);
            }
            "aggregations" | "aggs" => {
                if subs_seen {
                    return Err(DslError::parsing(
                        p.location(),
                        // ALLOC: error path; one message.
                        format!("Found two sub aggregation definitions under [{name}]"),
                    ));
                }
                subs_seen = true;
                // `parseAggregators` gives no factories for an empty object.
                // ALLOC: one name an enclosing aggregation, bounded by the nesting limit.
                metas.path.push(name.to_owned());
                let parsed =
                    parse_level(p, level.saturating_add(1), &mut definition.parents, metas);
                metas.path.pop();
                definition.subs = parsed?;
            }
            ty => {
                if let Some(agg) = &definition.agg {
                    return Err(DslError::parsing(
                        p.location(),
                        // ALLOC: error path; one message.
                        format!(
                            "Found two aggregation type definitions in [{name}]: [{}] and [{ty}]",
                            agg.metric.name()
                        ),
                    ));
                }
                if let Some(kind) = PipelineKind::served(ty) {
                    if kind.is_parent() {
                        let pipe = parent_parse::parse_body(p, name, kind)?;
                        if level == 0 {
                            return Err(parent_parse::at_top_level(&pipe));
                        }
                        pipes.push(pipe);
                    } else if level == 0 {
                        pipes.push(pipeline_parse::parse_body(p, name, kind)?);
                    } else {
                        metas
                            .siblings
                            .push(pipeline_parse::parse_body(p, name, kind)?);
                    }
                    definition.piped = true;
                    continue;
                }
                let named = Metric::from_name(ty).filter(|m| {
                    *m != Metric::ScriptedMetric || crate::painless_switch::native_compile()
                });
                let Some(metric) = named else {
                    if REGISTERED_AGGREGATIONS.contains(&ty) {
                        // ALLOC: error path; one message.
                        return Err(DslError::unsupported(&format!("the [{ty}] aggregation")));
                    }
                    // `NamedObjectNotFoundException`, the cause, is located
                    // where the definition's object starts.
                    let at = p.location();
                    let cause = Failure::plain(
                        "named_object_not_found_exception",
                        // ALLOC: error path; one message.
                        format!("[{}:{}] unknown field [{ty}]", at.line, at.column),
                    );
                    return Err(DslError::Failure(
                        parsing_failure(
                            at,
                            // ALLOC: error path; one message.
                            format!(
                                "Unknown aggregation type [{ty}]{}",
                                suggest(ty, REGISTERED_AGGREGATIONS)
                            ),
                        )
                        .caused_by(cause),
                    ));
                };
                let mut agg = MetricAgg {
                    // ALLOC: one name an aggregation, bounded by the body's recording.
                    name: name.to_owned(),
                    metric,
                    // ALLOC: empty; filled by the parse of its body.
                    field: String::new(),
                    cardinality: CardinalityOptions::default(),
                    percentiles: PercentilesOptions::default(),
                    sigma: crate::aggs::metric::DEFAULT_SIGMA,
                    top_hits: None,
                    terms: None,
                    histogram: None,
                    date_histogram: None,
                    auto_date: None,
                    range: None,
                    filters: None,
                    nested: None,
                    composite: None,
                    significant: None,
                    rare: None,
                    geo_grid: None,
                    scripted: None,
                    script: None,
                    script_keys: None,
                    wrap_longitude: true,
                    weight: None,
                    missing: None,
                    // ALLOC: empty; the definition's `aggs` fill it.
                    subs: Vec::new(),
                };
                if !parse_bucket(p, &mut agg)? {
                    match metric {
                        Metric::Percentiles | Metric::PercentileRanks => {
                            let (field, options, missing) =
                                parse_percentiles_body(p, metric, name)?;
                            (agg.field, agg.percentiles, agg.missing) = (field, options, missing);
                        }
                        Metric::TopHits => {
                            // ALLOC: one box a `top_hits`, bounded by the body's recording.
                            agg.top_hits = Some(Box::new(parse_top_hits_body(p, name)?));
                        }
                        Metric::GeoCentroid | Metric::GeoBounds => {
                            (agg.field, agg.wrap_longitude) = geo_parse::parse_body(p, metric)?;
                        }
                        Metric::WeightedAvg => {
                            let (field, missing, weight) = super::weighted::parse_body(p)?;
                            (agg.field, agg.missing) = (field, missing);
                            // ALLOC: one box a `weighted_avg`, bounded by the body's recording.
                            agg.weight = Some(Box::new(weight));
                        }
                        Metric::ScriptedMetric => {
                            // ALLOC: one box a `scripted_metric`, bounded by the body's recording.
                            agg.scripted = Some(Box::new(scripted_metric::parse_body(p, name)?));
                        }
                        _ => {
                            let (field, options, script, number, missing) =
                                parse_body::parse_metric_body(p, metric, name)?;
                            (agg.field, agg.cardinality, agg.script) = (field, options, script);
                            agg.missing = missing;
                            if metric == Metric::MedianAbsoluteDeviation {
                                agg.percentiles.compression = number;
                            } else {
                                agg.sigma = number;
                            }
                        }
                    }
                }
                definition.agg = Some(agg);
            }
        }
    }
    Ok(definition)
}
