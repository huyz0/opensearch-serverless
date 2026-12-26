//! The full-text and pattern queries of a forwarded search as the JSON the
//! reader's parser reads: `match`, and the queries read as a `TextQuery`.

use oss_transport::actions::search_shard::{Match, Param, TextQuery};
use serde_json::{Map, Value as Json, json};

use super::convert::{ConvertError, number, value};

/// A `match` query's body: its field holding every option Java sent, as
/// `MatchQueryBuilder.doXContent` writes them.
pub(super) fn match_body(m: &Match) -> Result<Map<String, Json>, ConvertError> {
    let mut inner = Map::new();
    inner.insert("query".to_owned(), value(&m.query)?);
    inner.insert(
        "operator".to_owned(),
        json!(if m.and { "AND" } else { "OR" }),
    );
    inner.insert("prefix_length".to_owned(), json!(m.prefix_length));
    inner.insert("max_expansions".to_owned(), json!(m.max_expansions));
    inner.insert(
        "fuzzy_transpositions".to_owned(),
        json!(m.fuzzy_transpositions),
    );
    if m.lenient {
        inner.insert("lenient".to_owned(), json!(true));
    }
    inner.insert(
        "zero_terms_query".to_owned(),
        json!(if m.zero_terms_all { "ALL" } else { "NONE" }),
    );
    for (key, text) in [
        ("analyzer", &m.analyzer),
        ("minimum_should_match", &m.minimum_should_match),
        ("fuzziness", &m.fuzziness),
    ] {
        if let Some(text) = text {
            inner.insert(key.to_owned(), json!(text));
        }
    }
    let mut outer = Map::new();
    outer.insert(m.field.clone(), Json::Object(inner));
    Ok(outer)
}

/// A full-text or pattern query's body: its options, under its field for a
/// field query. Fields with boosts print as `doXContent` prints them,
/// `field^boost`, a boost of 1 left out.
pub(super) fn text_body(t: &TextQuery) -> Result<Map<String, Json>, ConvertError> {
    let mut inner = Map::new();
    for (key, param) in &t.params {
        let json = match param {
            Param::Str(text) => json!(text),
            Param::Int(n) => json!(n),
            Param::Float(f) => number(f64::from(*f), "a query option")?,
            Param::Bool(b) => json!(b),
            Param::Value(v) => value(v)?,
            Param::Fields(list) => Json::Array(
                list.iter()
                    .map(|(field, b)| {
                        if (b - 1.0).abs() > f32::EPSILON {
                            json!(format!("{field}^{b}"))
                        } else {
                            json!(field)
                        }
                    })
                    .collect(),
            ),
        };
        inner.insert((*key).to_owned(), json);
    }
    Ok(match &t.field {
        Some(field) => {
            let mut outer = Map::new();
            outer.insert(field.clone(), Json::Object(inner));
            outer
        }
        None => inner,
    })
}
