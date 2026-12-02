//! `terms_set`: documents holding at least a per-document number of the
//! given terms, that number read from a numeric field or computed by a
//! Painless script.
//!
//! Ported from `TermsSetQueryBuilder.fromXContent`, its setters' checks and
//! `doToQuery`
//! (server/src/main/java/org/opensearch/index/query/TermsSetQueryBuilder.java)
//! at OpenSearch 3.10.0. The engine's `CoveringQuery` scores a match by the
//! sum of its matching terms' scores, as Lucene's does.

use std::sync::Arc;

use lucene_engine::painless_score::PainlessMinimum;
use lucene_engine::queries::FirstValueSource;
use lucene_engine::query_blob::Cursor;
use lucene_search::Clause;
use lucene_search::extended_query::ExtendedQuery;
use lucene_search::sandbox::search::CoveringQuery;
use lucene_search::values_source::LongValuesSource;

use super::function_score_script::{Lang, Param, ScriptScore, object_with};
use super::{More, function_score_painless, term_level};
use crate::dsl::bool_query::MAX_CLAUSES;
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{Value, float_value, name_value};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, match_none, term, unsupported};
use crate::mapping::FieldType;

/// Where each document's minimum comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum Minimum {
    /// `minimum_should_match_field`: the field's first value.
    Field(String),
    /// `minimum_should_match_script`.
    Script(ScriptScore),
    /// Neither, which OpenSearch refuses only when the query is built.
    Unset,
}

/// A parsed `terms_set` query.
#[derive(Clone, Debug, PartialEq)]
pub struct TermsSet {
    /// The field the terms are searched in.
    pub field: String,
    /// The terms; none matches nothing.
    pub values: Vec<Value>,
    /// How many must match, per document.
    pub minimum: Minimum,
}

fn unknown_token(p: &Parser<'_>, kind: Option<Kind>) -> DslError {
    DslError::parsing(
        p.location(),
        // ALLOC: error path; one message.
        format!(
            "[terms_set] unknown token [{}]",
            kind.map_or("null", Kind::name)
        ),
    )
}

fn does_not_support(p: &Parser<'_>, param: &str) -> DslError {
    DslError::parsing(
        p.location(),
        // ALLOC: error path; one message.
        format!("[terms_set] query does not support [{param}]"),
    )
}

/// `TermsSetQueryBuilder.fromXContent`: on the query object's start, ends
/// on its end.
pub fn parse(p: &mut Parser<'_>) -> Result<More, DslError> {
    let kind = p.next_token();
    if kind != Some(Kind::FieldName) {
        return Err(unknown_token(p, kind));
    }
    // ALLOC: the field name, bounded by the body's recording.
    let field = p.text().to_owned();
    let kind = p.next_token();
    if kind != Some(Kind::StartObject) {
        return Err(unknown_token(p, kind));
    }
    // ALLOC: one entry a term, bounded by the body's recording.
    let mut values = Vec::new();
    let (mut msm_field, mut script, mut boost) = (None, None, 1.0);
    let mut current = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => current = p.text(),
            Some(Kind::StartArray) if current == "terms" => {
                values.clear();
                term_level::parse_values(p, &mut values)?;
            }
            Some(Kind::StartObject) if current == "minimum_should_match_script" => {
                script = Some(object_with(p, crate::painless_switch::native_compile())?);
            }
            Some(Kind::StartArray | Kind::StartObject) => return Err(does_not_support(p, current)),
            // `VALUE_NULL` is not a value to `Token.isValue()`.
            Some(k @ (Kind::EndArray | Kind::Null)) => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!("[terms_set] unknown token [{}] after [{current}]", k.name()),
                ));
            }
            // ALLOC: the field name, bounded by the body's recording.
            Some(_) if current == "minimum_should_match_field" => {
                msm_field = Some(p.text().to_owned())
            }
            Some(_) if current == "boost" => boost = float_value(p)?,
            Some(_) if current == "_name" => name_value(p)?,
            Some(_) => return Err(does_not_support(p, current)),
        }
    }
    let kind = p.next_token();
    if kind != Some(Kind::EndObject) {
        return Err(unknown_token(p, kind));
    }
    let minimum = match (msm_field, script) {
        (Some(_), Some(_)) => {
            return Err(DslError::illegal(
                "A field has already been specified. Cannot specify both a field and script",
            ));
        }
        (Some(f), None) => Minimum::Field(f),
        (None, Some(s)) => Minimum::Script(s),
        (None, None) => Minimum::Unset,
    };
    // ALLOC: one box a terms_set query.
    let q = Box::new(TermsSet {
        field,
        values,
        minimum,
    });
    Ok(More::TermsSet(q, boost))
}

/// `doToQuery`: a covering query of the field's term queries.
pub fn build(cx: &QueryContext<'_>, q: &TermsSet) -> Result<Clause, Failure> {
    if q.values.is_empty() {
        return Ok(match_none());
    }
    if q.values.len() > MAX_CLAUSES {
        return Err(Failure::plain(
            "too_many_clauses",
            // ALLOC: error path; one message.
            format!("maxClauseCount is set to {MAX_CLAUSES}"),
        ));
    }
    // ALLOC: one query a term, at most MAX_CLAUSES.
    let mut queries = Vec::with_capacity(q.values.len());
    for v in &q.values {
        queries.push(term(cx, &q.field, v)?);
    }
    let minimum = minimum(cx, q)?;
    let covering = CoveringQuery::new(queries, minimum).map_err(|e| {
        // ALLOC: error path; one message.
        Failure::plain("illegal_argument_exception", e.to_string())
    })?;
    // ALLOC: one box a terms_set query.
    Ok(Clause::Extended(Box::new(ExtendedQuery::Covering(
        covering,
    ))))
}

/// `createValuesSource`.
fn minimum(cx: &QueryContext<'_>, q: &TermsSet) -> Result<Arc<dyn LongValuesSource>, Failure> {
    match &q.minimum {
        Minimum::Field(f) => field_minimum(cx, f),
        Minimum::Script(s) => script_minimum(cx, s, q.values.len()),
        Minimum::Unset => Err(Failure::plain(
            "illegal_state_exception",
            "No minimum should match has been specified",
        )),
    }
}

/// `FieldValuesSource` over the field's doc values: a whole number or a
/// date. OpenSearch also reads a decimal field's values cast to a long;
/// that is refused here until the engine reads them.
fn field_minimum(cx: &QueryContext<'_>, field: &str) -> Result<Arc<dyn LongValuesSource>, Failure> {
    let Some(f) = cx.mapping.get(field) else {
        return Err(Failure::opensearch(
            "query_shard_exception",
            // ALLOC: error path; one message.
            format!("failed to find minimum_should_match field [{field}]"),
        ));
    };
    let type_name = match &f.ty {
        FieldType::Int { name, .. } => *name,
        FieldType::Long => "long",
        FieldType::Date => "date",
        FieldType::Text => return Err(super::function_score_build::text_fielddata(field)),
        _ => {
            // ALLOC: error path; one message.
            return Err(unsupported(&format!(
                "[terms_set] a [minimum_should_match_field] that is not a whole number or a date, [{field}],"
            )));
        }
    };
    if !f.doc_values {
        return Err(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!(
                "Can't load fielddata on [{field}] because fielddata is unsupported on fields of type [{type_name}]. Use doc values instead."
            ),
        ));
    }
    // ALLOC: one source a terms_set query.
    Ok(Arc::new(FirstValueSource(field.to_owned())))
}

/// `ScriptLongValueSource`: the script's params with `num_terms` added.
fn script_minimum(
    cx: &QueryContext<'_>,
    script: &ScriptScore,
    num_terms: usize,
) -> Result<Arc<dyn LongValuesSource>, Failure> {
    if script.lang != Lang::Painless {
        return Err(unsupported(
            "[terms_set] a [minimum_should_match_script] in a language other than painless",
        ));
    }
    // ALLOC: one copy of the script, bounded by the request body.
    let mut with_count = script.clone();
    with_count.params.retain(|(k, _)| k != "num_terms");
    with_count.params.push((
        // ALLOC: one name.
        "num_terms".to_owned(),
        Param::Int(i32::try_from(num_terms).unwrap_or(i32::MAX)),
    ));
    let blob = function_score_painless::encode(cx.mapping, &with_count, 6)?;
    let minimum = PainlessMinimum::decode(&mut Cursor::new(&blob))
        .map_err(|_| Failure::plain("script_exception", "the script could not be set up"))?;
    // ALLOC: one source a terms_set query.
    Ok(Arc::new(minimum))
}

#[cfg(test)]
#[path = "terms_set_tests.rs"]
mod tests;
