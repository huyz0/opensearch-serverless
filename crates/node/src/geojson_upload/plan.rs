//! Reads an upload request and turns its features into documents.

use serde_json::{Map, Value, json};

/// The most features one upload carries.
pub(super) const MAX_FEATURES: usize = 10_000;

/// A feature that cannot be indexed, by its position in `data`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Failure {
    pub(super) index: usize,
    pub(super) reason: String,
}

/// An upload read: where it goes, the `_bulk` body of the features that
/// parse, the position of each in `data`, and the ones that did not.
#[derive(Debug)]
pub(super) struct Plan {
    pub(super) index: String,
    pub(super) field: String,
    pub(super) body: Vec<u8>,
    pub(super) positions: Vec<usize>,
    pub(super) failures: Vec<Failure>,
}

/// Why a whole request is refused.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refused {
    /// A part of the request is missing or not what it should be.
    Invalid(String),
    /// More features than one upload takes.
    TooMany,
}

fn invalid(reason: &str) -> Refused {
    // ALLOC: error path; one message.
    Refused::Invalid(reason.to_owned())
}

/// Reads `body` as an upload.
pub(super) fn read(body: &[u8]) -> Result<Plan, Refused> {
    let doc: Value =
        serde_json::from_slice(body).map_err(|_| invalid("the request body is not JSON"))?;
    let text = |key: &str| {
        doc.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let index = text("index").ok_or_else(|| invalid("[index] is required"))?;
    let field = text("field").ok_or_else(|| invalid("[field] is required"))?;
    if doc.get("type").and_then(Value::as_str) != Some("geo_point") {
        return Err(invalid("[type] must be [geo_point]"));
    }
    let data = doc
        .get("data")
        .ok_or_else(|| invalid("[data] is required"))?;
    let features = match data {
        Value::Array(list) => list,
        other => match other.get("features") {
            Some(Value::Array(list)) => list,
            _ => return Err(invalid("[data] must hold a [features] array")),
        },
    };
    if features.len() > MAX_FEATURES {
        return Err(Refused::TooMany);
    }
    let mut plan = Plan {
        index,
        field,
        // ALLOC: the documents of one upload, bounded by its body.
        body: Vec::new(),
        // ALLOC: one position a feature, at most MAX_FEATURES.
        positions: Vec::new(),
        failures: Vec::new(),
    };
    for (position, feature) in features.iter().enumerate() {
        match document(feature, &plan.field) {
            Ok(source) => {
                plan.body.extend_from_slice(
                    json!({"index": {"_index": plan.index}})
                        .to_string()
                        .as_bytes(),
                );
                plan.body.push(b'\n');
                plan.body.extend_from_slice(source.to_string().as_bytes());
                plan.body.push(b'\n');
                plan.positions.push(position);
            }
            Err(reason) => plan.failures.push(Failure {
                index: position,
                reason: reason.to_owned(),
            }),
        }
    }
    Ok(plan)
}

/// A Point feature as a document: its properties, and its coordinates in `field`.
fn document(feature: &Value, field: &str) -> Result<Value, &'static str> {
    let feature = feature.as_object().ok_or("the feature is not an object")?;
    let geometry = feature
        .get("geometry")
        .and_then(Value::as_object)
        .ok_or("the feature has no geometry")?;
    if geometry.get("type").and_then(Value::as_str) != Some("Point") {
        return Err("only a Point geometry is served for a geo_point");
    }
    let coordinates = geometry
        .get("coordinates")
        .and_then(Value::as_array)
        .filter(|c| c.len() >= 2)
        .ok_or("the Point has no [lon, lat] coordinates")?;
    let (Some(lon), Some(lat)) = (coordinates[0].as_f64(), coordinates[1].as_f64()) else {
        return Err("the Point's coordinates are not numbers");
    };
    let mut source: Map<String, Value> = match feature.get("properties") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(p)) => p.clone(),
        Some(_) => return Err("the feature's properties are not an object"),
    };
    source.insert(field.to_owned(), json!({"lat": lat, "lon": lon}));
    Ok(Value::Object(source))
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
