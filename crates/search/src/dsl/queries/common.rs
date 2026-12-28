//! `common`: the deprecated common terms query, a text analysed into terms
//! that split, by document frequency, into required rare terms and
//! optional frequent ones.
//!
//! Ported from `CommonTermsQueryBuilder` (server/src/main/java/org/
//! opensearch/index/query/CommonTermsQueryBuilder.java) at OpenSearch
//! 3.10.0: `fromXContent` with its messages, and `doToQuery` over the
//! engine's `CommonTermsQuery`, which the searcher rewrites against the
//! shard's document frequencies. `ExtendedCommonTermsQuery`'s
//! `minimum_should_match` specs become a table of minimums by clause count.

use std::collections::HashSet;

use lucene_search::Clause;
use lucene_search::common_terms::CommonTermsQuery;
use lucene_search::query_visitor::Occur;

use super::More;
use super::more_like_this::words::Analysis;
use super::single_field::{does_not_support, multiple_fields};
use crate::dsl::bool_query::MAX_CLAUSES;
use crate::dsl::error::DslError;
use crate::dsl::query::{Operator, parse_operator};
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{float_value, name_value, text_or_null};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, calculate_min_should_match, unsupported};
use crate::mapping::FieldType;

/// The query's name.
const NAME: &str = "common";

/// `DEFAULT_CUTOFF_FREQ`.
const DEFAULT_CUTOFF_FREQ: f32 = 0.01;

/// A parsed `common` query.
#[derive(Clone, Debug, PartialEq)]
pub struct Common {
    /// The field.
    pub field: String,
    /// The text.
    pub text: String,
    /// `analyzer`.
    pub analyzer: Option<String>,
    /// `minimum_should_match`, or its `low_freq`.
    pub low_freq_minimum_should_match: Option<String>,
    /// `minimum_should_match`'s `high_freq`.
    pub high_freq_minimum_should_match: Option<String>,
    /// `high_freq_operator`.
    pub high_freq_operator: Operator,
    /// `low_freq_operator`.
    pub low_freq_operator: Operator,
    /// `cutoff_frequency`.
    pub cutoff_frequency: f32,
}

/// What the parser has read so far.
struct Read<'r> {
    field: Option<&'r str>,
    text: Option<&'r str>,
    analyzer: Option<&'r str>,
    low: Option<&'r str>,
    high: Option<&'r str>,
    high_op: Operator,
    low_op: Operator,
    cutoff: f32,
    boost: f32,
}

/// `parser.objectText()` on a value token: the token's text, `None` for
/// a null; a structure has no text.
fn object_text<'r>(p: &Parser<'r>, kind: Kind) -> Result<Option<&'r str>, DslError> {
    if kind.is_value() {
        return Ok(text_or_null(p));
    }
    Err(DslError::parsing(
        p.location(),
        // ALLOC: error path; one message.
        format!("Can't get text on a {}", kind.name()),
    ))
}

/// The `minimum_should_match` object: its `low_freq` and `high_freq`.
fn minimums<'r>(p: &mut Parser<'r>, r: &mut Read<'r>, outer: &str) -> Result<(), DslError> {
    let mut inner = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => return Ok(()),
            Some(Kind::FieldName) => inner = p.text(),
            // `VALUE_NULL` is not a value to Java's `isValue`.
            Some(k) if k.is_value() && k != Kind::Null => match inner {
                "low_freq" => r.low = Some(p.text()),
                "high_freq" => r.high = Some(p.text()),
                _ => {
                    return Err(DslError::parsing(
                        p.location(),
                        // ALLOC: error path; one message.
                        format!("[{NAME}] query does not support [{inner}] for [{outer}]"),
                    ));
                }
            },
            Some(k) => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!(
                        "[{NAME}] unexpected token type [{}] after [{inner}]",
                        k.name()
                    ),
                ));
            }
        }
    }
}

/// The field's object: its parameters.
fn parameters<'r>(p: &mut Parser<'r>, r: &mut Read<'r>) -> Result<(), DslError> {
    let mut current = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => return Ok(()),
            Some(Kind::FieldName) => current = p.text(),
            Some(Kind::StartObject) if current == "minimum_should_match" => {
                minimums(p, r, current)?;
            }
            Some(Kind::StartObject) => return Err(does_not_support(p, NAME, current)),
            // Java's loop passes over a null, which is not a value to
            // `isValue`, as over an array's own tokens.
            Some(Kind::Null) => {}
            Some(k) if k.is_value() => match current {
                "query" => r.text = object_text(p, k)?,
                "analyzer" => r.analyzer = Some(p.text()),
                "disable_coord" => {}
                "boost" => r.boost = float_value(p)?,
                "high_freq_operator" => r.high_op = parse_operator(p.text())?,
                "low_freq_operator" => r.low_op = parse_operator(p.text())?,
                "minimum_should_match" => r.low = Some(p.text()),
                "cutoff_frequency" => r.cutoff = float_value(p)?,
                "_name" => name_value(p)?,
                _ => return Err(does_not_support(p, NAME, current)),
            },
            // Java's loop passes over an array's own tokens, reading its
            // values as the field's.
            Some(_) => {}
        }
    }
}

/// `CommonTermsQueryBuilder.fromXContent`: the parser is on the query
/// object's start, and ends on its end.
pub fn parse(p: &mut Parser<'_>) -> Result<More, DslError> {
    let mut r = Read {
        field: None,
        text: None,
        analyzer: None,
        low: None,
        high: None,
        high_op: Operator::Or,
        low_op: Operator::Or,
        cutoff: DEFAULT_CUTOFF_FREQ,
        boost: 1.0,
    };
    let mut current = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => current = p.text(),
            Some(Kind::StartObject) => {
                if let Some(f) = r.field {
                    return Err(multiple_fields(p, NAME, f, current));
                }
                r.field = Some(current);
                parameters(p, &mut r)?;
            }
            Some(k) => {
                let name = p.current_name().unwrap_or("");
                if let Some(f) = r.field {
                    return Err(multiple_fields(p, NAME, f, name));
                }
                r.field = Some(name);
                r.text = object_text(p, k)?;
            }
        }
    }
    let field = match r.field {
        Some(f) if !f.is_empty() => f,
        _ => return Err(DslError::illegal("field name is null or empty")),
    };
    let Some(text) = r.text else {
        return Err(DslError::illegal("text cannot be null"));
    };
    let q = Common {
        // ALLOC: the field, the text and the specs, once a common query.
        field: field.to_owned(),
        text: text.to_owned(),
        analyzer: r.analyzer.map(str::to_owned),
        low_freq_minimum_should_match: r.low.map(str::to_owned),
        high_freq_minimum_should_match: r.high.map(str::to_owned),
        high_freq_operator: r.high_op,
        low_freq_operator: r.low_op,
        cutoff_frequency: r.cutoff,
    };
    // ALLOC: one box a common query.
    Ok(More::Common(Box::new(q), r.boost))
}

fn occur(op: Operator) -> Occur {
    match op {
        Operator::Or => Occur::Should,
        Operator::And => Occur::Must,
    }
}

/// `ExtendedCommonTermsQuery.calcMinimumNumberShouldMatch` for every
/// count of optional clauses up to `terms`: a missing spec is 0.
fn by_count(spec: Option<&str>, terms: usize) -> Result<Option<Vec<usize>>, Failure> {
    let Some(spec) = spec else {
        return Ok(None);
    };
    // ALLOC: one entry a count, at most 2 * MAX_CLAUSES + 1 (the terms are capped).
    let mut table = Vec::with_capacity(terms.saturating_add(1));
    for n in 0..=terms {
        let n = i32::try_from(n).unwrap_or(i32::MAX);
        let min = calculate_min_should_match(n, spec)?;
        table.push(usize::try_from(min).unwrap_or(0));
    }
    Ok(Some(table))
}

/// `CommonTermsQueryBuilder.doToQuery`.
pub fn build(cx: &QueryContext<'_>, q: &Common) -> Result<Clause, Failure> {
    let field = q.field.as_str();
    // `context.fieldMapper`: refused, or read as text, when the mode says so.
    cx.field(field)?;
    // A field of a type this node does not search, such as a keyword with a
    // normalizer, would be analysed other than Java analyses it.
    if let Some(FieldType::Unsupported(_)) = cx.mapping.get(field).map(|f| &f.ty) {
        // ALLOC: error path; one message.
        let what = cx.mapping.get(field).map_or("", |f| f.ty.refusal_name());
        return Err(unsupported(&format!("searching {what} [{field}]")));
    }
    let analysis = Analysis::new(cx, field, q.analyzer.as_deref(), NAME)?;
    let mut query = CommonTermsQuery::new(
        occur(q.high_freq_operator),
        occur(q.low_freq_operator),
        q.cutoff_frequency,
    )
    // Unreachable: neither operator is `MUST_NOT`.
    // ALLOC: error path; one message.
    .map_err(|e| Failure::plain("illegal_argument_exception", e.to_string()))?;
    // Each frequency group's `BooleanQuery.Builder` refuses its clause past
    // the limit, so a text of more tokens than two groups hold is refused
    // whatever the frequencies, which bounds what the query holds. The
    // searcher then counts each distinct term a leaf of the rewritten query
    // and refuses past one more than its limit.
    // ALLOC: one entry a distinct term, at most MAX_CLAUSES + 1.
    let mut distinct = HashSet::new();
    let (mut tokens_over, mut distinct_over) = (false, false);
    analysis.words(&q.text, |w| {
        if query.terms.len() >= MAX_CLAUSES.saturating_mul(2) {
            tokens_over = true;
            return false;
        }
        if !distinct.contains(w) {
            if distinct.len() > MAX_CLAUSES {
                distinct_over = true;
                return false;
            }
            // ALLOC: one entry a distinct term.
            distinct.insert(w.to_owned());
        }
        // ALLOC: one term a token, at most 2 * MAX_CLAUSES.
        query.add(field, w.as_bytes());
        true
    })?;
    if tokens_over {
        return Err(Failure::plain(
            "too_many_clauses",
            // ALLOC: error path; one message.
            format!("maxClauseCount is set to {MAX_CLAUSES}"),
        ));
    }
    if distinct_over {
        return Err(Failure::plain(
            "too_many_nested_clauses",
            // ALLOC: error path; one message.
            format!(
                "Query contains too many nested clauses; maxClauseCount is set to {MAX_CLAUSES}"
            ),
        ));
    }
    // The minimums are read only for an optional group of a query of two
    // terms or more, which is when Java computes them.
    let terms = query.terms.len();
    fn read(op: Operator, spec: Option<&str>, terms: usize) -> Option<&str> {
        match op {
            Operator::Or if terms > 1 => spec,
            _ => None,
        }
    }
    query.low_freq_min_should_match_by_count = by_count(
        read(
            q.low_freq_operator,
            q.low_freq_minimum_should_match.as_deref(),
            terms,
        ),
        terms,
    )?;
    query.high_freq_min_should_match_by_count = by_count(
        read(
            q.high_freq_operator,
            q.high_freq_minimum_should_match.as_deref(),
            terms,
        ),
        terms,
    )?;
    Ok(query.into())
}

#[cfg(test)]
#[path = "common_tests.rs"]
mod tests;
