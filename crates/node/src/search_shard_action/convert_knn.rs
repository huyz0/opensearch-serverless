//! The k-NN plugin's `knn` and `script_score` of a forwarded search as the
//! JSON the reader's parser reads, as `KNNQueryBuilder` and
//! `ScriptScoreQueryBuilder` write their `doXContent`.

use oss_transport::actions::search_shard::{Generic, Knn, ScriptScore};
use serde_json::{Map, Value as Json, json};

use super::convert::{ConvertError, node, number};

/// A float as its shortest decimal text, which reads back to the same `f32`.
fn float(f: f32, what: &'static str) -> Result<Json, ConvertError> {
    number(f.to_string().parse::<f64>().unwrap_or(f64::NAN), what)
}

/// A generic value as JSON.
fn generic(g: &Generic) -> Result<Json, ConvertError> {
    Ok(match g {
        Generic::Null => Json::Null,
        // ALLOC: one string, at most the request's bytes.
        Generic::Str(s) => Json::String(s.clone()),
        Generic::Int(n) => json!(n),
        Generic::Long(n) => json!(n),
        Generic::Float(f) => float(*f, "a float param")?,
        Generic::Double(d) => number(*d, "a double param")?,
        Generic::Bool(b) => json!(b),
        Generic::List(items) => Json::Array(items.iter().map(generic).collect::<Result<_, _>>()?),
        Generic::Map(entries) => Json::Object(map(entries)?),
    })
}

fn map(entries: &[(String, Generic)]) -> Result<Map<String, Json>, ConvertError> {
    entries
        .iter()
        .map(|(k, v)| Ok((k.clone(), generic(v)?)))
        .collect()
}

/// A `knn` query's body: its field holding every option Java sent. The
/// radial `size` is the request's `size` (without `from`, as recorded): the
/// reader returns every document in range and the shard's collector keeps
/// its window, as a Java shard does, so it is not repeated.
pub(super) fn knn_body(k: &Knn) -> Result<Map<String, Json>, ConvertError> {
    let mut inner = Map::new();
    let vector = k
        .vector
        .iter()
        .map(|f| float(*f, "a knn vector value"))
        .collect::<Result<Vec<_>, _>>()?;
    inner.insert("vector".to_owned(), Json::Array(vector));
    if let Some(n) = k.k {
        inner.insert("k".to_owned(), json!(n));
    }
    if let Some(filter) = &k.filter {
        inner.insert("filter".to_owned(), node(filter)?);
    }
    if let Some(b) = k.ignore_unmapped {
        inner.insert("ignore_unmapped".to_owned(), json!(b));
    }
    if let Some(d) = k.max_distance {
        inner.insert("max_distance".to_owned(), float(d, "a knn max_distance")?);
    }
    if let Some(s) = k.min_score {
        inner.insert("min_score".to_owned(), float(s, "a knn min_score")?);
    }
    if !k.method_parameters.is_empty() {
        inner.insert(
            "method_parameters".to_owned(),
            Json::Object(map(&k.method_parameters)?),
        );
    }
    match k.rescore {
        Some((factor, true)) => {
            inner.insert(
                "rescore".to_owned(),
                json!({ "oversample_factor": float(factor, "a knn oversample_factor")? }),
            );
        }
        Some((_, false)) => {
            inner.insert("rescore".to_owned(), json!(false));
        }
        None => {}
    }
    if let Some(b) = k.expand_nested {
        inner.insert("expand_nested_docs".to_owned(), json!(b));
    }
    let mut outer = Map::new();
    outer.insert(k.field.clone(), Json::Object(inner));
    Ok(outer)
}

/// A `script_score` query's body.
pub(super) fn script_score_body(s: &ScriptScore) -> Result<Map<String, Json>, ConvertError> {
    let mut script = Map::new();
    script.insert("source".to_owned(), json!(s.source));
    if let Some(lang) = &s.lang {
        script.insert("lang".to_owned(), json!(lang));
    }
    if !s.options.is_empty() {
        script.insert("options".to_owned(), Json::Object(map(&s.options)?));
    }
    if !s.params.is_empty() {
        script.insert("params".to_owned(), Json::Object(map(&s.params)?));
    }
    let mut body = Map::new();
    body.insert("query".to_owned(), node(&s.query)?);
    body.insert("script".to_owned(), Json::Object(script));
    if let Some(m) = s.min_score {
        body.insert(
            "min_score".to_owned(),
            float(m, "a script_score min_score")?,
        );
    }
    Ok(body)
}
