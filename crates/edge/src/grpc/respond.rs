//! The node's JSON answer mapped onto a response message, field by field.
//!
//! A key the response message has no field for fails the call with `INTERNAL` naming it, so a
//! gap in the mapping shows as a failure and not as a silent drop. The one exception is
//! `ErrorCause`, whose extra keys are carried in its `metadata` map, as upstream does, and a
//! created point in time's `index` and `keep_alive_millis`, which are left out.

use prost_reflect::{DynamicMessage, FieldDescriptor, Kind, MapKey, MessageDescriptor, Value};
use serde_json::Value as Json;

use super::status::{INTERNAL, Status};

fn gap(path: &str, what: &str) -> Status {
    // ALLOC: an error text naming a key path, a few bytes.
    Status::new(
        INTERNAL,
        format!("the answer has {what} at {path}, which the gRPC mapping does not cover"),
    )
}

/// The JSON name of a field: a leading `x_` stands for `_`, as in `x_id` and `_id`.
fn json_name(field: &FieldDescriptor) -> String {
    match field.name().strip_prefix("x_") {
        // ALLOC: a field name, a few bytes.
        Some(rest) => format!("_{rest}"),
        None => field.name().to_owned(),
    }
}

/// Builds `desc` from a JSON object.
pub(crate) fn message(
    desc: &MessageDescriptor,
    json: &Json,
    path: &str,
) -> Result<DynamicMessage, Status> {
    let Json::Object(object) = json else {
        return Err(gap(path, "a value that is not an object"));
    };
    let mut out = DynamicMessage::new(desc.clone());
    let mut extra = serde_json::Map::new();
    for (key, value) in object {
        let Some(field) = desc.fields().find(|f| json_name(f) == *key) else {
            if desc.name() == "ErrorCause" {
                extra.insert(key.clone(), value.clone());
                continue;
            }
            if desc.name() == "CreatePITResponse"
                && matches!(key.as_str(), "index" | "keep_alive_millis")
            {
                continue;
            }
            // ALLOC: a key path, a few bytes.
            return Err(gap(&format!("{path}.{key}"), "a key"));
        };
        // ALLOC: a key path, a few bytes.
        let at = format!("{path}.{key}");
        if let Some(special) = wrapped(desc.name(), key, value, &at)? {
            out.set_field(&field, special);
            continue;
        }
        if value.is_null() {
            continue;
        }
        let converted = field_value(&field, value, &at)?;
        out.set_field(&field, converted);
    }
    if !extra.is_empty()
        && let Some(field) = desc.get_field_by_name("metadata")
    {
        out.set_field(&field, Value::Message(object_map(&Json::Object(extra))?));
    }
    Ok(out)
}

fn field_value(field: &FieldDescriptor, json: &Json, path: &str) -> Result<Value, Status> {
    if field.is_list() {
        let Json::Array(items) = json else {
            return Err(gap(path, "a value that is not an array"));
        };
        // ALLOC: the answer being mapped, within `grpc_max_message` and charged at start.
        let mut out = Vec::new();
        for (i, item) in items.iter().enumerate() {
            // ALLOC: an element path, a few bytes.
            out.push(scalar(&field.kind(), item, &format!("{path}[{i}]"))?);
        }
        return Ok(Value::List(out));
    }
    if field.is_map() {
        return Err(gap(path, "a map"));
    }
    scalar(&field.kind(), json, path)
}

fn scalar(kind: &Kind, json: &Json, path: &str) -> Result<Value, Status> {
    let wrong = || gap(path, "a value of another type");
    Ok(match kind {
        Kind::Bool => Value::Bool(json.as_bool().ok_or_else(wrong)?),
        Kind::Int32 => Value::I32(
            json.as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(wrong)?,
        ),
        Kind::Int64 => Value::I64(json.as_i64().ok_or_else(wrong)?),
        Kind::Float => Value::F32(json.as_f64().ok_or_else(wrong)? as f32),
        Kind::Double => Value::F64(json.as_f64().ok_or_else(wrong)?),
        // ALLOC: the answer being mapped, within `grpc_max_message` and charged at start.
        Kind::String => Value::String(json.as_str().ok_or_else(wrong)?.to_owned()),
        Kind::Message(desc) if desc.full_name() == "org.opensearch.protobufs.ObjectMap" => {
            Value::Message(object_map(json)?)
        }
        Kind::Message(desc) if desc.name() == "FieldValue" => Value::Message(field_value_of(json)?),
        // ALLOC: the document text, within the answer already held (`grpc_max_message`).
        Kind::Bytes => Value::Bytes(serde_json::to_vec(json).map_err(|_| wrong())?.into()),
        Kind::Enum(desc) => {
            let word = json.as_str().ok_or_else(wrong)?;
            // ALLOC: an enum value name, a few bytes.
            let name = format!("{}_{}", enum_prefix(desc.name()), word.to_ascii_uppercase());
            Value::EnumNumber(desc.get_value_by_name(&name).ok_or_else(wrong)?.number())
        }
        Kind::Message(desc) => Value::Message(message(desc, json, path)?),
        _ => return Err(gap(path, "a type the mapping does not read")),
    })
}

/// `TotalHitsRelation` as `TOTAL_HITS_RELATION`.
fn enum_prefix(type_name: &str) -> String {
    // ALLOC: an enum type name, a few bytes.
    let mut prefix = String::new();
    for (i, c) in type_name.char_indices() {
        if i > 0 && c.is_ascii_uppercase() {
            prefix.push('_');
        }
        prefix.push(c.to_ascii_uppercase());
    }
    prefix
}

/// The fields whose message wraps a `oneof` the JSON spells as a plain value: a hit's score,
/// the maximum score and the total hit count.
fn wrapped(message: &str, key: &str, json: &Json, path: &str) -> Result<Option<Value>, Status> {
    let (wrapper, number_field, null_field) = match (message, key) {
        ("HitsMetadata", "max_score") => ("HitsMetadataMaxScore", "float", Some("null_value")),
        ("HitsMetadataHitsInner", "_score") => ("HitXScore", "double", Some("null_value")),
        ("HitsMetadata", "total") => ("HitsMetadataTotal", "int64", None),
        _ => return Ok(None),
    };
    let desc = super::schema::message(wrapper);
    let mut out = DynamicMessage::new(desc.clone());
    let (name, value) = match json {
        Json::Null if null_field.is_some() => {
            (null_field.unwrap_or_default(), Value::EnumNumber(1))
        }
        Json::Number(n) => (
            number_field,
            match number_field {
                "float" => Value::F32(n.as_f64().ok_or_else(|| gap(path, "a number"))? as f32),
                // Stock SearchHitProtoUtils widens SearchHit.getScore() from float to double.
                "double" => Value::F64(f64::from(
                    n.as_f64().ok_or_else(|| gap(path, "a number"))? as f32
                )),
                _ => Value::I64(n.as_i64().ok_or_else(|| gap(path, "a number"))?),
            },
        ),
        Json::Object(_) if message == "HitsMetadata" => (
            "total_hits",
            Value::Message(message_of("TotalHits", json, path)?),
        ),
        _ => return Err(gap(path, "a value of another type")),
    };
    if let Some(field) = desc.get_field_by_name(name) {
        out.set_field(&field, value);
    }
    Ok(Some(Value::Message(out)))
}

fn message_of(name: &str, json: &Json, path: &str) -> Result<DynamicMessage, Status> {
    message(&super::schema::message(name), json, path)
}

/// A JSON scalar as `FieldValue`, the schema's typed value.
fn field_value_of(json: &Json) -> Result<DynamicMessage, Status> {
    let desc = super::schema::message("FieldValue");
    let mut out = DynamicMessage::new(desc.clone());
    let (name, value) = match json {
        Json::Null => ("null_value", Value::EnumNumber(1)),
        Json::Bool(b) => ("bool", Value::Bool(*b)),
        Json::String(s) => ("string", Value::String(s.clone())),
        Json::Number(n) => {
            let desc = super::schema::message("GeneralNumber");
            let mut number = DynamicMessage::new(desc.clone());
            let (name, value) = match n.as_i64() {
                Some(i) => ("int64_value", Value::I64(i)),
                None => ("double_value", Value::F64(n.as_f64().unwrap_or(0.0))),
            };
            if let Some(field) = desc.get_field_by_name(name) {
                number.set_field(&field, value);
            }
            ("general_number", Value::Message(number))
        }
        _ => return Err(gap("FieldValue", "a value that is not a scalar")),
    };
    if let Some(field) = desc.get_field_by_name(name) {
        out.set_field(&field, value);
    }
    Ok(out)
}

/// A JSON value as `ObjectMap`, the schema's free-form object.
pub(crate) fn object_map(json: &Json) -> Result<DynamicMessage, Status> {
    let map_desc = super::schema::message("ObjectMap");
    let Json::Object(object) = json else {
        return Err(gap("ObjectMap", "a value that is not an object"));
    };
    let mut out = DynamicMessage::new(map_desc.clone());
    // ALLOC: the answer being mapped, within `grpc_max_message` and charged at start.
    let mut entries = std::collections::HashMap::new();
    for (key, value) in object {
        entries.insert(
            MapKey::String(key.clone()),
            Value::Message(object_value(value)?),
        );
    }
    if let Some(field) = map_desc.get_field_by_name("fields") {
        out.set_field(&field, Value::Map(entries));
    }
    Ok(out)
}

fn object_value(json: &Json) -> Result<DynamicMessage, Status> {
    let desc = super::schema::message("ObjectMap.Value");
    let mut out = DynamicMessage::new(desc.clone());
    let (name, value) = match json {
        Json::Null => ("null_value", Value::EnumNumber(1)),
        Json::Bool(b) => ("bool", Value::Bool(*b)),
        Json::Number(n) => match n.as_i64() {
            Some(i) => ("int64", Value::I64(i)),
            None => ("double", Value::F64(n.as_f64().unwrap_or(0.0))),
        },
        Json::String(s) => ("string", Value::String(s.clone())),
        Json::Object(_) => ("object_map", Value::Message(object_map(json)?)),
        Json::Array(items) => {
            let list_desc = super::schema::message("ObjectMap.ListValue");
            let mut list = DynamicMessage::new(list_desc.clone());
            // ALLOC: the answer being mapped, within `grpc_max_message` and charged at start.
            let mut values = Vec::new();
            for item in items {
                values.push(Value::Message(object_value(item)?));
            }
            if let Some(field) = list_desc.get_field_by_name("value") {
                list.set_field(&field, Value::List(values));
            }
            ("list_value", Value::Message(list))
        }
    };
    if let Some(field) = desc.get_field_by_name(name) {
        out.set_field(&field, value);
    }
    Ok(out)
}

#[cfg(test)]
#[path = "tests/respond.rs"]
mod tests;
