//! The `intervals` query's `doToQuery` and its rules' `getSource`, ported
//! from `IntervalQueryBuilder` and `IntervalsSourceProvider` at OpenSearch
//! 3.10.0 over the engine's `IntervalQuery` and `IntervalBuilder`.

use lucene_analysis::TokenStream as _;
use lucene_search::Clause;
use lucene_search::extended_query::ExtendedQuery;
use lucene_search::intervals::builder::{
    analyzed_tokens_in_mode, can_combine_sources, combine_sources,
};
use lucene_search::intervals::{IntervalQuery, Intervals as Src, IntervalsSource};

use super::distance_feature::type_name;
use super::geo_distance::engine_refusal;
use super::intervals::{AllOf, Filter, Intervals, MatchRule, Rule};
use super::intervals_clauses::{check, leaves, no_overlap_fold};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, match_none, unsupported};
use crate::mapping::FieldType;

fn illegal(reason: String) -> Failure {
    Failure::plain("illegal_argument_exception", reason)
}

/// `extractFields`: every `use_field` under the rule, not counting its
/// filters', which Java's `extractFields` does not visit either.
fn use_fields<'a>(rule: &'a Rule, out: &mut Vec<&'a str>) {
    match rule {
        Rule::Match(m) => {
            if let Some(f) = &m.use_field {
                // ALLOC: one entry a `use_field`, bounded by the body's recording.
                out.push(f);
            }
        }
        Rule::AnyOf(rules, _) => rules.iter().for_each(|r| use_fields(r, out)),
        Rule::AllOf(a) => a.rules.iter().for_each(|r| use_fields(r, out)),
        Rule::Terms(t) => {
            if let Some(f) = t.use_field() {
                // ALLOC: one entry a `use_field`, bounded by the body's recording.
                out.push(f);
            }
        }
    }
}

/// `doToQuery`.
pub fn build(cx: &QueryContext<'_>, q: &Intervals) -> Result<Clause, Failure> {
    if cx.field(&q.field)?.is_none() {
        return Ok(match_none());
    }
    // ALLOC: one entry a `use_field`, bounded by the body's recording.
    let mut masked = Vec::new();
    use_fields(&q.rule, &mut masked);
    for f in &masked {
        if cx.field(f)?.is_none() {
            return Ok(match_none());
        }
    }
    let source = source(cx, &q.rule, &q.field)?;
    check(leaves(&source))?;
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
            check(
                sources
                    .iter()
                    .fold(0usize, |n, s| n.saturating_add(leaves(s))),
            )?;
            let s = Src::or(sources).map_err(|e| engine_refusal(&e))?;
            filtered(cx, s, filter.as_deref(), field)
        }
        Rule::AllOf(a) => all_of(cx, a, field),
        Rule::Terms(t) => {
            super::intervals_terms::source(cx, t, field, |f| {
                if matches!(**t, super::intervals_terms::TermRule::Prefix { .. }) {
                    // `MappedFieldType.intervals`, which names the type.
                    return text_field(cx, f).map(|_| ());
                }
                // `checkPositions`: only an indexed text field has positions.
                match cx.field(f)? {
                    Some(m) if matches!(m.ty, FieldType::Text) && m.indexed => Ok(()),
                    _ => Err(illegal(
                        // ALLOC: error path; one message.
                        format!(
                            "Cannot create intervals over field [{f}] with no positions indexed"
                        ),
                    )),
                }
            })
        }
    }
}

fn all_of(cx: &QueryContext<'_>, a: &AllOf, field: &str) -> Result<IntervalsSource, Failure> {
    // ALLOC: one source a listed rule, bounded by the body's recording.
    let sources = a
        .rules
        .iter()
        .map(|r| source(cx, r, field))
        .collect::<Result<Vec<_>, _>>()?;
    // ALLOC: one count a listed rule, as above.
    let counts: Vec<usize> = sources.iter().map(leaves).collect();
    if a.mode == lucene_search::intervals::builder::IntervalMode::UnorderedNoOverlap {
        check(no_overlap_fold(&counts))?;
    } else {
        check(counts.iter().fold(0usize, |n, c| n.saturating_add(*c)))?;
    }
    let ordered_phrase =
        a.max_gaps == 0 && a.mode == lucene_search::intervals::builder::IntervalMode::Ordered;
    if ordered_phrase && !can_combine_sources(&sources).map_err(|e| engine_refusal(&e))? {
        // ALLOC: error path; one message.
        return Err(illegal("Too many disjunctions to expand".to_owned()));
    }
    let s = combine_sources(sources, a.max_gaps, a.mode).map_err(|e| engine_refusal(&e))?;
    // A phrase pulls its sources' disjunctions up into one block each.
    check(leaves(&s))?;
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
    let f = text_field(cx, field)?;
    if f.diverges() {
        // ALLOC: error path; one message.
        return Err(unsupported(&format!(
            "an [intervals] query on field [{field}], which reads a query apart from its index analyzer"
        )));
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
        check(token_count(cx, field, &m.query)?)?;
        let mut ts = cx
            .analyzer
            .token_stream(field, &m.query)
            // ALLOC: error path; one message.
            .map_err(|e| illegal(format!("Error analyzing interval text: {e}")))?;
        return analyzed_tokens_in_mode(&mut ts, m.max_gaps, m.mode).map_err(engine);
    };
    cx.mark_volatile();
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
    check(tokens.len())?;
    let mut stream = crate::pinned::ListStream::new(tokens);
    analyzed_tokens_in_mode(&mut stream, m.max_gaps, m.mode).map_err(engine)
}

/// The mapping of `field`, which intervals can be read from: a text field
/// with positions (`checkPositions`), else Java's refusals.
fn text_field<'m>(
    cx: &QueryContext<'m>,
    field: &str,
) -> Result<&'m crate::mapping::Field, Failure> {
    let Some(f) = cx.field(field)? else {
        // An unmapped `use_field` inside a filter, which `extractFields` does
        // not see: Java fails on its missing field type.
        return Err(illegal(
            // ALLOC: error path; one message.
            format!("no field [{field}] to read intervals from"),
        ));
    };
    match &f.ty {
        FieldType::Text if !f.indexed => {
            return Err(illegal(
                // ALLOC: error path; one message.
                format!("Cannot create intervals over field [{field}] with no positions indexed"),
            ));
        }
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
    Ok(f)
}

/// The tokens of `text`, counted before any is kept: each is at least one
/// term of the built source, so past the clause limit the text is refused
/// before it is built.
fn token_count(cx: &QueryContext<'_>, field: &str, text: &str) -> Result<usize, Failure> {
    // ALLOC: error path; one message.
    let analysis =
        |e: lucene_analysis::AnalysisError| illegal(format!("Error analyzing interval text: {e}"));
    let mut ts = cx.analyzer.token_stream(field, text).map_err(analysis)?;
    ts.reset().map_err(analysis)?;
    let mut n = 0usize;
    while ts.increment_token().map_err(analysis)? {
        n = n.saturating_add(1);
    }
    ts.end().map_err(analysis)?;
    Ok(n)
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
    check(leaves(&input).saturating_add(leaves(&by)))?;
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
