//! `rank_feature`: the documents holding a `rank_feature` field's value,
//! scored by a function of it.
//!
//! Ported from `RankFeatureQueryBuilder`'s parser and `doToQuery`
//! (modules/mapper-extras/src/main/java/org/opensearch/index/query/RankFeatureQueryBuilder.java)
//! at OpenSearch 3.10.0. The field's value is the frequency of the term
//! named after it in the `_feature` field (`FeatureField`); the engine's
//! `FeatureQuery` scores it with Lucene's `newSaturationQuery`,
//! `newLogQuery`, `newSigmoidQuery` or `newLinearQuery`.

use std::sync::Arc;

use lucene_search::Clause;
use lucene_search::document::DocumentQuery;
use lucene_search::document::feature_field as Feature;
use lucene_search::extended_query::{DocumentClause, ExtendedQuery};
use oss_doc::mapping::json::java_float;

use super::More;
use super::geo_distance::engine_refusal;
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{float_value, name_value, suggest};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, match_none, unsupported};

/// The fields the query's parser (named `feature`) declares.
const DECLARED: [&str; 7] = [
    "field",
    "boost",
    "_name",
    "log",
    "saturation",
    "sigmoid",
    "linear",
];

/// The field `rank_feature` values are indexed in (`RankFeatureMetaFieldMapper`).
const FEATURE_FIELD: &str = "_feature";

/// `RankFeatureQueryBuilder.ScoreFunction`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Function {
    /// `S / (S + pivot)`; without a pivot, the feature's mean value.
    Saturation(Option<f32>),
    /// `log(scaling_factor + S)`.
    Log(f32),
    /// `S^exp / (S^exp + pivot^exp)`: the pivot and the exponent.
    Sigmoid(f32, f32),
    /// `S`.
    Linear,
}

/// A parsed `rank_feature` query.
#[derive(Clone, Debug, PartialEq)]
pub struct RankFeature {
    /// `field`.
    pub field: String,
    /// The scoring function, saturation by default.
    pub function: Function,
}

fn type_error(p: &Parser<'_>, parser: &str, name: &str, kind: Option<Kind>) -> DslError {
    DslError::xcontent(
        p.location(),
        // ALLOC: error path; one message.
        &format!(
            "[{parser}] {name} doesn't support values of type: {}",
            kind.map_or("null", Kind::name)
        ),
        None,
    )
}

/// `[<parser>] failed to parse field [<name>]`, caused by `cause`, as
/// `ObjectParser.parseValue` wraps a field parser's failure.
fn failed(p: &Parser<'_>, parser: &str, name: &str, cause: DslError) -> DslError {
    DslError::xcontent(
        p.location(),
        // ALLOC: error path; one message.
        &format!("[{parser}] failed to parse field [{name}]"),
        Some(cause),
    )
}

fn unknown(p: &Parser<'_>, parser: &str, name: &str, declared: &[&str]) -> DslError {
    DslError::xcontent(
        p.location(),
        // ALLOC: error path; one message.
        &format!(
            "[{parser}] unknown field [{name}]{}",
            suggest(name, declared)
        ),
        None,
    )
}

/// `Required [a, b]` for the missing ones of `fields`.
fn required(fields: &[(&str, bool)]) -> Result<(), DslError> {
    let missing: Vec<&str> = fields
        .iter()
        .filter(|(_, m)| *m)
        .map(|(n, _)| *n)
        // ALLOC: error path; at most two names.
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    // ALLOC: error path; one message.
    Err(DslError::illegal(format!(
        "Required [{}]",
        missing.join(", ")
    )))
}

/// One function's object parser: on its start, ends on its end.
fn function(p: &mut Parser<'_>, name: &str) -> Result<Function, DslError> {
    let declared: &[&str] = match name {
        "log" => &["scaling_factor"],
        "saturation" => &["pivot"],
        "sigmoid" => &["pivot", "exponent"],
        _ => &[],
    };
    let (mut first, mut second) = (None, None);
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {}
            Some(_) => continue,
        }
        let key = p.text();
        let Some(i) = declared.iter().position(|d| *d == key) else {
            return Err(unknown(p, name, key, declared));
        };
        let kind = p.next_token();
        if !matches!(kind, Some(Kind::Number | Kind::String)) {
            return Err(type_error(p, name, key, kind));
        }
        let v = float_value(p).map_err(|e| failed(p, name, key, e))?;
        if i == 0 {
            first = Some(v);
        } else {
            second = Some(v);
        }
    }
    Ok(match name {
        "log" => {
            required(&[("scaling_factor", first.is_none())])?;
            Function::Log(first.unwrap_or(1.0))
        }
        "saturation" => Function::Saturation(first),
        "sigmoid" => {
            required(&[("pivot", first.is_none()), ("exponent", second.is_none())])?;
            Function::Sigmoid(first.unwrap_or(1.0), second.unwrap_or(1.0))
        }
        _ => Function::Linear,
    })
}

/// The `ConstructingObjectParser` of `rank_feature`: on the query object's
/// start, ends on its end.
pub fn parse(p: &mut Parser<'_>) -> Result<More, DslError> {
    let mut field = None;
    let mut boost = 1.0;
    // ALLOC: none until a function is given; at most four.
    let mut functions = Vec::new();
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {}
            Some(_) => continue,
        }
        let name = p.text();
        if !DECLARED.contains(&name) {
            return Err(unknown(p, "feature", name, &DECLARED));
        }
        let kind = p.next_token();
        match (name, kind) {
            // ALLOC: one name a query.
            ("field", Some(Kind::String)) => field = Some(p.text().to_owned()),
            ("boost", Some(Kind::Number | Kind::String)) => {
                boost = float_value(p).map_err(|e| failed(p, "feature", name, e))?;
            }
            ("_name", Some(Kind::String)) => name_value(p)?,
            ("log" | "saturation" | "sigmoid" | "linear", Some(Kind::StartObject)) => {
                let f = function(p, name).map_err(|e| failed(p, "feature", name, e))?;
                // ALLOC: as above.
                functions.push(f);
            }
            _ => return Err(type_error(p, "feature", name, kind)),
        }
    }
    let Some(field) = field else {
        return Err(DslError::illegal("Required [field]"));
    };
    let function = match functions.as_slice() {
        [] => Function::Saturation(None),
        [one] => *one,
        _ => {
            return Err(DslError::Failure(
                Failure::plain(
                    "x_content_parse_exception",
                    "Failed to build [feature] after last required field arrived",
                )
                .caused_by(
                    DslError::illegal(
                        "Can only specify one of [log], [saturation], [sigmoid] and [linear]",
                    )
                    .into_failure(),
                ),
            ));
        }
    };
    // ALLOC: one box a rank_feature query.
    Ok(More::RankFeature(
        Box::new(RankFeature { field, function }),
        boost,
    ))
}

fn illegal(reason: String) -> Failure {
    Failure::plain("illegal_argument_exception", reason)
}

/// `ScoreFunction.toQuery` over `_feature`: Lucene's checks of the
/// function's parameters, with Java's float text, then the engine's query.
fn feature_query(
    field: &str,
    function: Function,
    positive: bool,
) -> Result<Box<dyn DocumentQuery>, Failure> {
    let refuse = |what: &str, v: f32| {
        // ALLOC: error path; one message.
        Err(illegal(format!("{what}, got: {}", java_float(v))))
    };
    let query = match function {
        Function::Log(_) if !positive => {
            return Err(illegal(
                "Cannot use the [log] function with a field that has a negative score impact as it would trigger negative scores"
                    // ALLOC: error path; one message.
                    .to_owned(),
            ));
        }
        Function::Log(a) if !(a >= 1.0 && a.is_finite()) => {
            return refuse("scalingFactor must be >= 1", a);
        }
        Function::Log(a) => Feature::new_log_query(FEATURE_FIELD, field, 1.0, a),
        Function::Saturation(Some(k)) | Function::Sigmoid(k, _) if !(k > 0.0 && k.is_finite()) => {
            return refuse("pivot must be > 0", k);
        }
        Function::Sigmoid(_, e) if !(e > 0.0 && e.is_finite()) => {
            return refuse("exp must be > 0", e);
        }
        Function::Saturation(None) => Feature::new_saturation_query_auto(FEATURE_FIELD, field),
        Function::Saturation(Some(k)) => {
            Feature::new_saturation_query(FEATURE_FIELD, field, 1.0, k)
        }
        Function::Sigmoid(k, e) => Feature::new_sigmoid_query(FEATURE_FIELD, field, 1.0, k, e),
        Function::Linear => Feature::new_linear_query(FEATURE_FIELD, field, 1.0),
    };
    query.map_err(|e| engine_refusal(&e))
}

/// `RankFeatureFieldType.existsQuery` of the field `field`: its feature's term.
pub(crate) fn exists(field: &str) -> Clause {
    // ALLOC: the field name and the term, once a query.
    Clause::Term(lucene_search::TermQuery::new(
        FEATURE_FIELD,
        field.as_bytes(),
    ))
}

/// `doToQuery`: the function over the field's feature, nothing for an
/// unmapped field.
pub fn build(cx: &QueryContext<'_>, q: &RankFeature) -> Result<Clause, Failure> {
    let Some(f) = cx.mapping.get(&q.field) else {
        let parent = q.field.rsplit_once('.').map(|(parent, _)| parent);
        if parent
            .and_then(|p| cx.mapping.get(p))
            .is_some_and(|p| p.ty.refusal_name() == "a [rank_features] field")
        {
            return Err(unsupported(
                "a [rank_feature] query on a feature of a [rank_features] field",
            ));
        }
        return Ok(match_none());
    };
    let Some(positive) = f.rank_feature else {
        if let crate::mapping::FieldType::Unsupported(what) = &f.ty {
            // ALLOC: error path; one message.
            return Err(unsupported(&format!(
                "[rank_feature] on {what} [{}]",
                q.field
            )));
        }
        // ALLOC: error path; one message.
        return Err(illegal(format!(
            "[rank_feature] query only works on [rank_feature] fields and features of [rank_features] fields, not [{}]",
            super::distance_feature::type_name(&f.ty)
        )));
    };
    let query = feature_query(&q.field, q.function, positive)?;
    // ALLOC: one key a rank_feature query.
    let key = format!("rank_feature({},{:?})", q.field, q.function);
    // ALLOC: one box a rank_feature query.
    Ok(Clause::Extended(Box::new(ExtendedQuery::Document(
        DocumentClause::new(key, Arc::from(query)),
    ))))
}

#[cfg(test)]
#[path = "rank_feature_tests.rs"]
mod tests;
