//! A stock shard search's sort keys as the body's `sort`, and the search
//! source sorted by them.

use oss_reader::dsl::{MAX_RECORDED_BYTES, Recorder, SearchSource, source};
use oss_transport::actions::search_shard::hit_options::{Sort, SortMode, SortOrder};
use oss_transport::actions::search_shard::{Source, Value};
use serde_json::{Map, Value as Json, json};

use super::convert::{ConvertError, body, value, write_aggs};

/// One sort key as the body's `sort` writes it.
fn sort_key(key: &Sort) -> Result<Json, ConvertError> {
    let order = |o: SortOrder| match o {
        SortOrder::Asc => "asc",
        SortOrder::Desc => "desc",
    };
    Ok(match key {
        Sort::Score(o) => json!({ "_score": { "order": order(*o) } }),
        Sort::Field(f) => {
            let mut options = Map::new();
            if let Some(o) = f.order {
                options.insert("order".to_owned(), json!(order(o)));
            }
            if !matches!(f.missing, Value::Null) {
                options.insert("missing".to_owned(), value(&f.missing)?);
            }
            if let Some(mode) = f.mode {
                let name = match mode {
                    SortMode::Min => "min",
                    SortMode::Max => "max",
                    SortMode::Sum => "sum",
                    SortMode::Avg => "avg",
                    SortMode::Median => "median",
                };
                options.insert("mode".to_owned(), json!(name));
            }
            if let Some(t) = &f.unmapped_type {
                options.insert("unmapped_type".to_owned(), json!(t));
            }
            if let Some(t) = &f.numeric_type {
                options.insert("numeric_type".to_owned(), json!(t));
            }
            let mut one = Map::new();
            // ALLOC: one name a sort key.
            one.insert(f.field.clone(), Json::Object(options));
            Json::Object(one)
        }
    })
}

/// As [`search_source`](super::convert::search_source), sorted by `sort` in order; by score when empty.
///
/// # Errors
///
/// As [`search_source`](super::convert::search_source).
pub fn search_source_sorted(source: &Source, sort: &[Sort]) -> Result<SearchSource, ConvertError> {
    let mut top = body(source)?;
    if !sort.is_empty()
        && let Json::Object(map) = &mut top
    {
        let keys = sort.iter().map(sort_key).collect::<Result<Vec<_>, _>>()?;
        map.insert("sort".to_owned(), Json::Array(keys));
    }
    let mut text = serde_json::to_vec(&top).map_err(|_| ConvertError::Number("the body"))?;
    if !source.aggregations.is_empty() {
        // Written by hand after the rest of the body: a JSON map would sort
        // the aggregations, and the answer lists them in the request's order.
        text.pop(); // the closing brace
        text.extend_from_slice(b",\"aggs\":");
        write_aggs(&source.aggregations, &mut text)?;
        text.push(b'}');
    }
    let mut rec = Recorder::new(MAX_RECORDED_BYTES);
    let mut tokenizer = source::tokenizer();
    tokenizer
        .feed(&text, &mut rec)
        .map_err(ConvertError::Parse)?;
    tokenizer.finish(&mut rec).map_err(ConvertError::Parse)?;
    SearchSource::parse(&rec).map_err(ConvertError::Parse)
}
