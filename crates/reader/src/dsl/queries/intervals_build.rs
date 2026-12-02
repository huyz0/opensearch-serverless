//! The `intervals` query's `doToQuery` and its rules' `getSource`, ported
//! from `IntervalQueryBuilder` and `IntervalsSourceProvider` at OpenSearch
//! 3.10.0 over the engine's `IntervalQuery` and `IntervalBuilder`.

use lucene_search::Clause;
use lucene_search::extended_query::ExtendedQuery;
use lucene_search::intervals::builder::{
    analyzed_tokens_in_mode, can_combine_sources, combine_sources,
};
use lucene_search::intervals::{IntervalQuery, Intervals as Src, IntervalsSource};

use super::distance_feature::type_name;
use super::geo_distance::engine_refusal;
use super::intervals::{AllOf, Filter, Intervals, MatchRule, Rule};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, match_none, unsupported};
use crate::mapping::FieldType;

fn illegal(reason: String) -> Failure {
    Failure::plain("illegal_argument_exception", reason)
}

/// `extractFields`: every `use_field` under the rule.
fn use_fields<'a>(rule: &'a Rule, out: &mut Vec<&'a str>) {
    let filter_rule = |f: &'a Option<Box<Filter>>| f.as_deref().map(|f| &f.rule);
    match rule {
        Rule::Match(m) => {
            if let Some(f) = &m.use_field {
                // ALLOC: one entry a `use_field`, bounded by the body's recording.
                out.push(f);
            }
            if let Some(r) = filter_rule(&m.filter) {
                use_fields(r, out);
            }
        }
        Rule::AnyOf(rules, filter) => {
            rules.iter().for_each(|r| use_fields(r, out));
            if let Some(r) = filter_rule(filter) {
                use_fields(r, out);
            }
        }
        Rule::AllOf(a) => {
            a.rules.iter().for_each(|r| use_fields(r, out));
            if let Some(r) = filter_rule(&a.filter) {
                use_fields(r, out);
            }
        }
    }
}

/// `doToQuery`.
pub fn build(cx: &QueryContext<'_>, q: &Intervals) -> Result<Clause, Failure> {
    if cx.mapping.get(&q.field).is_none() {
        return Ok(match_none());
    }
    // ALLOC: one entry a `use_field`, bounded by the body's recording.
    let mut masked = Vec::new();
    use_fields(&q.rule, &mut masked);
    if masked.iter().any(|f| cx.mapping.get(f).is_none()) {
        return Ok(match_none());
    }
    let source = source(cx, &q.rule, &q.field)?;
    // ALLOC: one box a query.
    Ok(Clause::Extended(Box::new(ExtendedQuery::Interval(
        IntervalQuery::new(q.field.as_str(), source),
    ))))
}

/// `getSource(context, fieldType)`: the rule's intervals over `field`.
fn source(cx: &QueryContext<'_>, rule: &Rule, field: &str) -> Result<IntervalsSource, Failure> {
    match rule {
        Rule::Match(m) => match_source(cx, m, field),
        Rule::AnyOf(rules, filter) => {
            // ALLOC: one source a listed rule, bounded by the body's recording.
            let sources = rules
                .iter()
                .map(|r| source(cx, r, field))
                .collect::<Result<Vec<_>, _>>()?;
            let s = Src::or(sources).map_err(|e| engine_refusal(&e))?;
            filtered(cx, s, filter.as_deref(), field)
        }
        Rule::AllOf(a) => all_of(cx, a, field),
    }
}

fn all_of(cx: &QueryContext<'_>, a: &AllOf, field: &str) -> Result<IntervalsSource, Failure> {
    // ALLOC: one source a listed rule, bounded by the body's recording.
    let sources = a
        .rules
        .iter()
        .map(|r| source(cx, r, field))
        .collect::<Result<Vec<_>, _>>()?;
    let ordered_phrase =
        a.max_gaps == 0 && a.mode == lucene_search::intervals::builder::IntervalMode::Ordered;
    if ordered_phrase && !can_combine_sources(&sources).map_err(|e| engine_refusal(&e))? {
        // ALLOC: error path; one message.
        return Err(illegal("Too many disjunctions to expand".to_owned()));
    }
    let s = combine_sources(sources, a.max_gaps, a.mode).map_err(|e| engine_refusal(&e))?;
    filtered(cx, s, a.filter.as_deref(), field)
}

/// `Match.getSource`: the text analysed in the rule's mode, over
/// `use_field` in its place when given.
fn match_source(
    cx: &QueryContext<'_>,
    m: &MatchRule,
    field: &str,
) -> Result<IntervalsSource, Failure> {
    let target = m.use_field.as_deref().unwrap_or(field);
    let s = analysed(cx, m, target)?;
    let s = match &m.use_field {
        Some(f) => Src::fix_field(f.as_str(), s),
        None => s,
    };
    // The filter reads the field the text was analysed for.
    filtered(cx, s, m.filter.as_deref(), target)
}

/// `TextFieldType.intervals(text, maxGaps, mode, analyzer, false)`.
fn analysed(cx: &QueryContext<'_>, m: &MatchRule, field: &str) -> Result<IntervalsSource, Failure> {
    let Some(f) = cx.mapping.get(field) else {
        // An unmapped `use_field` matched nothing before any source was built.
        return Err(illegal(
            // ALLOC: error path; one message.
            format!("no field [{field}] to read intervals from"),
        ));
    };
    match &f.ty {
        FieldType::Text => {}
        FieldType::Unsupported(_) => {
            // ALLOC: error path; one message.
            return Err(unsupported(&format!(
                "[intervals] on {} [{field}]",
                f.ty.refusal_name()
            )));
        }
        other => {
            return Err(illegal(
                // ALLOC: error path; one message.
                format!(
                    "Can only use interval queries on text fields - not on [{field}] which is of type [{}]",
                    type_name(other)
                ),
            ));
        }
    }
    let engine = |e: lucene_search::Error| engine_refusal(&e);
    let pin = match m.analyzer.as_deref() {
        None => f.analyzer.as_deref(),
        Some("standard") => None,
        Some(other) => {
            // ALLOC: error path; one message.
            return Err(unsupported(&format!(
                "an [intervals] rule with analyzer [{other}]"
            )));
        }
    };
    let Some(pin) = pin else {
        let mut ts = cx
            .analyzer
            .token_stream(field, &m.query)
            // ALLOC: error path; one message.
            .map_err(|e| illegal(format!("Error analyzing interval text: {e}")))?;
        return analyzed_tokens_in_mode(&mut ts, m.max_gaps, m.mode).map_err(engine);
    };
    let Some(pinned) = cx.pinned else {
        return Err(Failure::plain(
            "extension_unavailable",
            // ALLOC: error path; one message.
            format!("field [{field}] is analysed by [{pin}], which this node cannot run"),
        ));
    };
    let tokens = pinned.tokens(pin, &m.query).map_err(|why| {
        let kind = if why.starts_with("extension_busy") {
            "extension_busy"
        } else {
            "extension_unavailable"
        };
        Failure::plain(kind, why)
    })?;
    let mut stream = crate::pinned::ListStream::new(tokens);
    analyzed_tokens_in_mode(&mut stream, m.max_gaps, m.mode).map_err(engine)
}

/// `IntervalFilter.filter`: `input` filtered by the filter's rule.
fn filtered(
    cx: &QueryContext<'_>,
    input: IntervalsSource,
    filter: Option<&Filter>,
    field: &str,
) -> Result<IntervalsSource, Failure> {
    let Some(filter) = filter else {
        return Ok(input);
    };
    let by = source(cx, &filter.rule, field)?;
    let engine = |e: lucene_search::Error| engine_refusal(&e);
    match filter.kind.as_str() {
        "containing" => Src::containing(input, by).map_err(engine),
        "contained_by" => Src::contained_by(input, by).map_err(engine),
        "not_containing" => Src::not_containing(input, by).map_err(engine),
        "not_contained_by" => Src::not_contained_by(input, by).map_err(engine),
        "overlapping" => Ok(Src::overlapping(input, by)),
        "not_overlapping" => Ok(Src::non_overlapping(input, by)),
        "before" => Src::before(input, by).map_err(engine),
        "after" => Src::after(input, by).map_err(engine),
        other => Err(illegal(
            // ALLOC: error path; one message.
            format!("Unknown filter type [{other}]"),
        )),
    }
}

#[cfg(test)]
#[path = "intervals_search_tests.rs"]
mod search_tests;
