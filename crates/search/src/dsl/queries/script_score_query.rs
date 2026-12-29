//! The `script_score` query, as `ScriptScoreQueryBuilder.fromXContent` reads
//! it, and the k-NN plugin's `knn` script language (`knn_score`).
//!
//! A script of another language is `function_score` with that one function
//! replacing the query's score. A `knn_score` script is the plugin's exact
//! search. Its scorer reads the values of the documents its query matches.

use lucene_engine::function_score::{Combine, ScoreMode};

use super::More;
use super::function_score::{Entry, Function, FunctionScore};
use super::function_score_script::{Param, ScriptScore, finish};
use super::knn::{Knn, Mode, ScriptSpace};
use crate::dsl::error::DslError;
use crate::dsl::query::parse_inner;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::float_value;

/// What the `script` object held.
enum Script {
    /// A script `function_score` runs.
    Score(ScriptScore),
    /// The plugin's `knn_score`.
    Knn {
        field: String,
        vector: Vec<f32>,
        space: ScriptSpace,
    },
}

fn refuse(what: &str) -> DslError {
    // ALLOC: error path; one message.
    DslError::unsupported(&format!("[script_score] {what}"))
}

/// The `query_value` array, the parser on its start.
fn query_value(p: &mut Parser<'_>) -> Result<Vec<f32>, DslError> {
    // ALLOC: one number a dimension, bounded by the body.
    let mut out = Vec::new();
    loop {
        match p.next_token() {
            Some(Kind::EndArray) | None => return Ok(out),
            Some(Kind::Number) => out.push(float_value(p)?),
            Some(_) => {
                return Err(DslError::illegal(
                    "[script_score] [query_value] must be an array of numbers",
                ));
            }
        }
    }
}

/// A script's params and its `query_value` vector, when it has one.
type Params = (Vec<(String, Param)>, Option<Vec<f32>>);

/// The `params` of a script that may be `knn_score`: its `query_value` array
/// is read here, the rest as any script's params.
fn params_with_vector(p: &mut Parser<'_>) -> Result<Params, DslError> {
    // ALLOC: one entry a param, bounded by the body.
    let mut params = Vec::new();
    let mut vector = None;
    while p.next_token() == Some(Kind::FieldName) {
        // ALLOC: bounded by the body.
        let key = p.text().to_owned();
        match p.next_token() {
            Some(Kind::StartArray) if key == "query_value" => vector = Some(query_value(p)?),
            Some(Kind::Number) => {
                let v = Param::of_number(p.text())
                    .ok_or_else(|| DslError::illegal("[script] a param is not a number"))?;
                params.push((key, v));
            }
            // ALLOC: bounded by the body.
            Some(Kind::String) => params.push((key, Param::Str(p.text().to_owned()))),
            Some(Kind::Bool) => params.push((key, Param::Bool(p.text() == "true"))),
            _ => return Err(refuse("a script param that is not a number or a string")),
        }
    }
    Ok((params, vector))
}

/// The `script` object, the parser on its start.
fn script(p: &mut Parser<'_>) -> Result<Script, DslError> {
    let (mut source, mut lang, mut id) = (None, None, None);
    // ALLOC: empty until a param is read, bounded by the body.
    let (mut params, mut vector) = (Vec::new(), None);
    while p.next_token() == Some(Kind::FieldName) {
        // ALLOC: bounded by the script's source.
        let name = p.text().to_owned();
        match (name.as_str(), p.next_token()) {
            // ALLOC: bounded by the script's source.
            ("source" | "inline", Some(Kind::String)) => source = Some(p.text().to_owned()),
            // ALLOC: bounded by the script's source.
            ("lang", Some(Kind::String)) => lang = Some(p.text().to_owned()),
            // ALLOC: bounded by the id.
            ("id", Some(Kind::String)) => id = Some(p.text().to_owned()),
            ("params", Some(Kind::StartObject)) => (params, vector) = params_with_vector(p)?,
            _ => {
                // ALLOC: error path; one message.
                return Err(DslError::illegal(format!(
                    "[script] unknown script field [{name}]"
                )));
            }
        }
    }
    if lang.as_deref() != Some("knn") {
        let painless = crate::painless_switch::native_compile();
        return finish(source, lang, params, id, painless).map(Script::Score);
    }
    if source.as_deref() != Some("knn_score") || id.is_some() {
        return Err(refuse("a [knn] script must be [source] [knn_score]"));
    }
    let text = |key: &str| {
        params.iter().find_map(|(k, v)| match v {
            Param::Str(s) if k == key => Some(s.as_str()),
            _ => None,
        })
    };
    let Some(field) = text("field") else {
        return Err(DslError::illegal(
            "[script_score] [knn_score] requires the param [field]",
        ));
    };
    let Some(vector) = vector else {
        return Err(DslError::illegal(
            "[script_score] [knn_score] requires the param [query_value], an array of numbers",
        ));
    };
    let space = match text("space_type") {
        Some("l2") => ScriptSpace::L2,
        Some("l1") => ScriptSpace::L1,
        Some("linf") => ScriptSpace::LInf,
        Some("cosinesimil") => ScriptSpace::Cosine,
        Some("innerproduct") => ScriptSpace::InnerProduct,
        Some(_) => return Err(refuse("unsupported [knn_score] [space_type]")),
        None => {
            return Err(DslError::illegal(
                "[script_score] [knn_score] requires the param [space_type]",
            ));
        }
    };
    Ok(Script::Knn {
        // ALLOC: bounded by the body.
        field: field.to_owned(),
        vector,
        space,
    })
}

/// `ScriptScoreQueryBuilder.fromXContent`: the parser is on the object's start.
pub fn parse(p: &mut Parser<'_>) -> Result<More, DslError> {
    let (mut query, mut script_found) = (None, None);
    let (mut boost, mut min_score) = (1.0, None);
    let mut current = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => current = p.text(),
            Some(Kind::StartObject) if current == "query" => query = Some(parse_inner(p)?),
            Some(Kind::StartObject) if current == "script" => script_found = Some(script(p)?),
            Some(Kind::Number | Kind::String) if current == "boost" => boost = float_value(p)?,
            Some(Kind::Number | Kind::String) if current == "min_score" => {
                min_score = Some(float_value(p)?);
            }
            Some(_) if current == "_name" => crate::dsl::values::name_value(p)?,
            Some(_) => {
                // ALLOC: error path; one message.
                return Err(DslError::illegal(format!(
                    "[script_score] unknown field [{current}]"
                )));
            }
        }
    }
    let Some(query) = query else {
        return Err(DslError::illegal("[script_score] requires a [query]"));
    };
    let Some(found) = script_found else {
        return Err(DslError::illegal("[script_score] requires a [script]"));
    };
    if boost < 0.0 {
        return Err(refuse("a negative [boost]"));
    }
    Ok(match found {
        Script::Score(script) => More::FunctionScore(
            // ALLOC: one box a query, bounded by the body.
            Box::new(FunctionScore {
                query: Some(query),
                // ALLOC: one entry.
                functions: vec![Entry {
                    filter: None,
                    weight: None,
                    function: Some(Function::Script(script)),
                }],
                score_mode: ScoreMode::Multiply,
                boost_mode: Combine::Replace,
                max_boost: f32::MAX,
                min_score,
            }),
            boost,
        ),
        Script::Knn {
            field,
            vector,
            space,
        } => {
            // ALLOC: one box a knn query, bounded by the body.
            More::Knn(Box::new(Knn {
                field,
                vector,
                // `min_score`, compared with the boosted score as
                // `ScriptScoreQuery`'s `MinScoreScorer` does; none keeps all.
                mode: Mode::MinScore(min_score.unwrap_or(0.0)),
                filter: Some(query),
                boost,
                ignore_unmapped: false,
                method_parameters: None,
                rescore: None,
                expand_nested_docs: false,
                script_space: Some(space),
            }))
        }
    })
}
