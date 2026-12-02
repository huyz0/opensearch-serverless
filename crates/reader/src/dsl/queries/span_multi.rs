//! `span_multi`: a multi-term query (`prefix`, `wildcard`, `regexp`,
//! `fuzzy`, `range`) as a span query.
//!
//! Ported from `SpanMultiTermQueryBuilder` (server/src/main/java/org/
//! opensearch/index/query/SpanMultiTermQueryBuilder.java) at OpenSearch
//! 3.10.0: `fromXContent` with its messages, and `doToQuery` over the
//! engine's `SpanNode::multi_term`.
//!
//! Java expands the inner query with `SpanBooleanQueryRewriteWithMaxClause`,
//! every term up to 1024; the engine's searcher expands it with every term
//! (`SCORING_SPAN_QUERY_REWRITE`) and refuses the rewritten span tree past
//! its clause-count visitor's limit.

use lucene_search::Clause;
use lucene_search::extended_query::{
    ExtendedQuery, MultiTermQuery, MultiTermSource, RewriteMethod,
};
use lucene_search::spans::SpanNode;

use super::More;
use super::build::{to_clause, type_name};
use super::case_insensitive::Kind as CaseKind;
use super::spans::Span;
use crate::dsl::error::DslError;
use crate::dsl::query::{Query, does_not_support, next_or_end, parse_inner};
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{float_value, name_value};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, build, field_type, unsupported};
use crate::mapping::FieldType;

const Q: &str = "span_multi";

/// `SpanMultiTermQueryBuilder.fromXContent`: the parser is on the query
/// object's start, and ends on its end.
pub fn parse(p: &mut Parser<'_>) -> Result<(Span, f32), DslError> {
    let mut boost = 1.0;
    let mut inner = None;
    let mut current = "";
    while let Some(token) = next_or_end(p, Kind::EndObject) {
        match token {
            Kind::FieldName => current = p.text(),
            Kind::StartObject if current == "match" => {
                let query = parse_inner(p)?;
                if let Query::Named(n) = &query
                    && is_multi_term(&n.query)
                {
                    return Err(DslError::unsupported(
                        "a [_name] on the [match] clause of [span_multi]",
                    ));
                }
                if !is_multi_term(&query) {
                    return Err(DslError::parsing(
                        p.location(),
                        "[span_multi] [match] must be of type multi term query",
                    ));
                }
                // ALLOC: one box a span_multi query, bounded by the body's recording.
                inner = Some(Box::new(query));
            }
            Kind::StartObject | Kind::StartArray => {
                return Err(does_not_support(p, Q, current));
            }
            _ => match current {
                "boost" => boost = float_value(p)?,
                "_name" => name_value(p)?,
                _ => return Err(does_not_support(p, Q, current)),
            },
        }
    }
    let Some(inner) = inner else {
        return Err(DslError::parsing(
            p.location(),
            "[span_multi] must have [match] multi term query clause",
        ));
    };
    Ok((Span::Multi(inner), boost))
}

/// `instanceof MultiTermQueryBuilder`.
fn is_multi_term(q: &Query) -> bool {
    match q {
        Query::Range { .. } => true,
        Query::More(m) => matches!(
            **m,
            More::Prefix { .. }
                | More::Wildcard { .. }
                | More::Regexp { .. }
                | More::Fuzzy { .. }
                | More::CaseInsensitive {
                    kind: CaseKind::Prefix | CaseKind::Wildcard | CaseKind::Regexp,
                    ..
                }
        ),
        _ => false,
    }
}

/// `SpanMultiTermQueryBuilder.doToQuery`.
pub fn node(cx: &QueryContext<'_>, inner: &Query) -> Result<SpanNode, Failure> {
    match inner {
        Query::More(m) => match &**m {
            // `fieldType.spanPrefixQuery`, which reads neither
            // `case_insensitive` nor the analyzer.
            More::Prefix { field, value, .. }
            | More::CaseInsensitive {
                kind: CaseKind::Prefix,
                field,
                value,
                ..
            } => prefix(cx, field, value),
            More::Fuzzy { .. } => Err(unsupported("a [fuzzy] query inside [span_multi]")),
            other => wrap(to_clause(other, cx)?, field_of(inner)),
        },
        Query::Range { field, .. } => match build(inner, cx)? {
            Clause::MatchNoDocs(_) => Ok(SpanNode::no_match(field.as_str())),
            _ => Err(unsupported("a [range] query inside [span_multi]")),
        },
        _ => Err(unsupported("this query inside [span_multi]")),
    }
}

/// `TextFieldType.spanPrefixQuery` (with no `index_prefixes`), and
/// `MappedFieldType.spanPrefixQuery`'s refusal for every other type.
fn prefix(cx: &QueryContext<'_>, field: &str, value: &str) -> Result<SpanNode, Failure> {
    match field_type(cx, field)? {
        // `PrefixQueryBuilder.doRewrite`: an unmapped field matches nothing.
        None => Ok(SpanNode::no_match(field)),
        Some(FieldType::Text) => Ok(spans_of(MultiTermSource::Prefix(
            lucene_search::PrefixQuery::new(field, value.as_bytes()),
        ))),
        Some(other) => Err(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!(
                "Can only use span prefix queries on text fields - not on [{field}] which is of \
                 type [{}]",
                type_name(other)
            ),
        )),
    }
}

/// The inner query's field, which `SpanMatchNoDocsQuery` reports.
fn field_of(q: &Query) -> &str {
    match q {
        Query::More(m) => match &**m {
            More::Wildcard { field, .. }
            | More::Regexp { field, .. }
            | More::CaseInsensitive { field, .. } => field,
            _ => "",
        },
        _ => "",
    }
}

/// The built inner query with its constant-score and boost wrappers taken
/// off (the inner boost is dropped), as a span wrapper.
fn wrap(mut clause: Clause, field: &str) -> Result<SpanNode, Failure> {
    let clause = loop {
        match clause {
            Clause::ConstantScore(c) => clause = *c.inner,
            Clause::Boost(b) => clause = *b.inner,
            other => break other,
        }
    };
    let source = match clause {
        Clause::MatchNoDocs(_) => return Ok(SpanNode::no_match(field)),
        Clause::Wildcard(q) => MultiTermSource::Wildcard(q),
        Clause::Regexp(q) => MultiTermSource::Regexp(q),
        Clause::Extended(e) => match *e {
            ExtendedQuery::MultiTerm(m) => m.source,
            _ => return Err(unsupported("this query inside [span_multi]")),
        },
        _ => return Err(unsupported("this query inside [span_multi]")),
    };
    Ok(spans_of(source))
}

/// `SpanMultiTermQueryWrapper` over `source`, expanded to every term.
fn spans_of(source: MultiTermSource) -> SpanNode {
    SpanNode::multi_term(MultiTermQuery::new(source, RewriteMethod::ScoringBoolean))
}

#[cfg(test)]
#[path = "span_multi_tests.rs"]
mod tests;
