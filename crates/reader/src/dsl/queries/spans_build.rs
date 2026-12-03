//! The span queries' `doToQuery`, ported from the builders at OpenSearch
//! 3.10.0 over the engine's `SpanNode` (lucene-rust's span queries).

use lucene_search::Clause;
use lucene_search::extended_query::ExtendedQuery;
use lucene_search::spans::SpanNode;

use super::geo_distance::engine_refusal;
use super::intervals_clauses::check;
use super::spans::Span;
use crate::dsl::values::Value;
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, term, unsupported};

fn illegal(reason: String) -> Failure {
    Failure::plain("illegal_argument_exception", reason)
}

/// `doToQuery` of a span query at the top of a query tree, held to the
/// clause limit as `IndexSearcher`'s visitor counts its terms.
pub fn build(cx: &QueryContext<'_>, s: &Span) -> Result<Clause, Failure> {
    let node = node(cx, s)?;
    check(node.term_count())?;
    // ALLOC: one box a span query.
    Ok(Clause::Extended(Box::new(ExtendedQuery::Span(node))))
}

/// `SpanTermQueryBuilder.doToQuery`: the field type's term, or the value's
/// bytes on an unmapped field.
fn span_term(cx: &QueryContext<'_>, field: &str, value: &Value) -> Result<SpanNode, Failure> {
    if cx.field(field)?.is_none() {
        // ALLOC: the field and the term, once a span term.
        return Ok(SpanNode::term(field, value.text().as_bytes().to_vec()));
    }
    match term(cx, field, value)? {
        Clause::Term(t) => Ok(SpanNode::term(t.field, t.term)),
        Clause::ConstantScore(c) => match *c.inner {
            Clause::Term(t) => Ok(SpanNode::term(t.field, t.term)),
            _ => Err(not_a_term(field)),
        },
        _ => Err(not_a_term(field)),
    }
}

/// `MappedFieldType.extractTerm` of a field whose term query is not one
/// term (a number, a date): Java names the query's class, which this node
/// cannot; refused as not supported.
fn not_a_term(field: &str) -> Failure {
    // ALLOC: error path; one message.
    unsupported(&format!("a [span_term] on the non-text field [{field}]"))
}

fn node(cx: &QueryContext<'_>, s: &Span) -> Result<SpanNode, Failure> {
    let engine = |e: lucene_search::Error| engine_refusal(&e);
    match s {
        Span::Term(field, value) => span_term(cx, field, value),
        Span::Near {
            clauses,
            slop,
            in_order,
        } => near(cx, clauses, *slop, *in_order),
        Span::Or(clauses) => {
            // ALLOC: one node a clause, bounded by the body's recording.
            let nodes = clauses
                .iter()
                .map(|c| node(cx, c))
                .collect::<Result<Vec<_>, _>>()?;
            SpanNode::or(nodes).map_err(engine)
        }
        Span::Not {
            include,
            exclude,
            pre,
            post,
        } => SpanNode::not(node(cx, include)?, node(cx, exclude)?, *pre, *post).map_err(engine),
        Span::First(inner, end) => Ok(SpanNode::first(node(cx, inner)?, *end)),
        Span::Containing(big, little) => {
            SpanNode::containing(node(cx, big)?, node(cx, little)?).map_err(engine)
        }
        Span::Within(big, little) => {
            SpanNode::within(node(cx, big)?, node(cx, little)?).map_err(engine)
        }
        Span::Masking(inner, field) => {
            // `context.fieldMapper`, as `FieldMaskingSpanQueryBuilder` reads it.
            cx.field(field)?;
            // ALLOC: the masked field's name, once a masking clause.
            Ok(SpanNode::field_masking(node(cx, inner)?, field.as_str()))
        }
        Span::Gap(..) => Err(unsupported("a [span_gap] outside a [span_near]")),
        Span::Multi(inner) => super::span_multi::node(cx, inner),
    }
}

/// `SpanNearQueryBuilder.doToQuery` over `SpanNearQuery.Builder`.
fn near(
    cx: &QueryContext<'_>,
    clauses: &[Span],
    slop: i32,
    in_order: bool,
) -> Result<SpanNode, Failure> {
    // The parser refuses an empty list; one clause is that clause.
    if let [only] = clauses {
        if let Span::Gap(..) = only {
            return Err(unsupported("a [span_near] of one [span_gap]"));
        }
        return node(cx, only);
    }
    // ALLOC: one node a clause, bounded by the body's recording.
    let mut nodes: Vec<SpanNode> = Vec::with_capacity(clauses.len());
    let mut field: Option<String> = None;
    for c in clauses {
        let n = match c {
            Span::Gap(f, width) => {
                // `queryFieldName`: a mapped field's name is the name as written.
                let gap_field = f.as_str();
                cx.field(gap_field)?;
                if field.as_deref().is_some_and(|near| near != gap_field) {
                    return Err(illegal(
                        // ALLOC: error path; one message.
                        "[span_near] clauses must have same field".to_owned(),
                    ));
                }
                if !in_order {
                    return Err(illegal(
                        // ALLOC: error path; one message.
                        "Gaps can only be added to ordered near queries".to_owned(),
                    ));
                }
                // ALLOC: the gap's field name, once a gap.
                SpanNode::gap(gap_field, *width)
            }
            other => {
                let n = node(cx, other)?;
                if let (Some(near), Some(f)) = (field.as_deref(), n.field())
                    && near != f
                {
                    return Err(illegal(
                        // ALLOC: error path; one message.
                        format!("Cannot add clause {n} to SpanNearQuery for field {near}"),
                    ));
                }
                n
            }
        };
        if field.is_none() {
            // ALLOC: one name a near query.
            field = n.field().map(str::to_owned);
        }
        nodes.push(n);
    }
    SpanNode::near(nodes, slop, in_order).map_err(|e| engine_refusal(&e))
}

#[cfg(test)]
#[path = "spans_build_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "spans_search_tests.rs"]
mod search_tests;
