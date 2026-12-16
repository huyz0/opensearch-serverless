//! `fields`: each hit's values of the fields asked for, read from its
//! `_source`.
//!
//! Ported from `FieldFetcher`, `FetchFieldsPhase`, `SourceValueFetcher`,
//! `XContentMapValues.extractValue` and the `valueFetcher` of the keyword,
//! text, number and date mappers (server/src/main/java/org/opensearch/), at
//! the OpenSearch tip the Java shell builds on. A field's values are looked up
//! at its source path, nested arrays are flattened breadth first, and each
//! value is read as its mapper reads it. The hit's `fields` object comes out
//! in `java.util.HashMap` order.

use std::collections::VecDeque;
use std::io::{self, Write};

use oss_rest::write_json_str;

use super::docvalue_fields::{DocValueField, HitField, ValueKind};
use super::source_filter::scratch_bytes;
use super::source_geo::GeoRead;
use super::source_map::{Value, java_hash_order, read};
use super::source_normalize::Normalize;
use super::source_values::{finite, to_double, to_float, to_half, to_text, to_whole};
use crate::aggs::metric::date_text::write_date;
use crate::date::parse_to_millis;
use crate::dsl::queries::build::simple_match;
use crate::dsl::tokens::{Kind, Recorder};
use crate::failure::Failure;
use crate::mapping::{FieldType, Mapping};
use crate::search::ShardError;

/// How a field's source values are read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceType {
    /// `keyword` with a normalizer: the value's text, unless longer than
    /// `ignore_above`, as the normalizer writes it.
    Normalized(Option<i64>, Normalize),
    /// `keyword`: the value's text, unless longer than `ignore_above`.
    Keyword(Option<i64>),
    /// `text`: the value's text.
    Text,
    /// `byte`, `short` or `integer`, with the type's range.
    Int(i64, i64),
    /// `long`.
    Long,
    /// `double`: a finite double.
    Double,
    /// `float`: a finite float.
    Float,
    /// `half_float`: a float that is finite as a half.
    HalfFloat,
    /// `scaled_float` with this scaling factor (its bits): the value rounded at the factor.
    Scaled(u64),
    /// `date` in the default format.
    Date,
    /// `geo_point`: WKT when set, else GeoJSON.
    GeoPoint(GeoRead),
    /// `ip`: the address as `InetAddresses.toAddrString` writes it.
    Ip,
    /// `boolean`: `true` or `false`, an empty string `false`.
    Boolean,
}

/// Where a `fields` entry's values sit and how they read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceFetch {
    /// The dotted path in `_source`.
    pub path: String,
    /// How a value reads.
    pub ty: SourceType,
}

fn bad_request(reason: String) -> ShardError {
    ShardError {
        status: 400,
        failure: Failure::plain("illegal_argument_exception", reason),
    }
}

fn unsupported(what: &str) -> ShardError {
    // ALLOC: error path; one message.
    bad_request(format!("{what} is not supported by this node yet"))
}

/// What the `fields` API cannot be combined with in one request, as a refusal.
///
/// # Errors
///
/// A refusal when another way of adding fields to a hit is asked for.
pub fn check_alone(others: bool) -> Result<(), ShardError> {
    if others {
        return Err(unsupported(
            "[fields] together with [docvalue_fields], [script_fields] or [collapse]",
        ));
    }
    Ok(())
}

/// `FieldFetcher.create`: each entry's mapped fields over `mapping`, in the
/// order the hit's `fields` object writes them.
///
/// # Errors
///
/// OpenSearch's refusal of a `format` on a field that takes none, or this
/// node's for a field it does not read.
pub fn resolve(entries: &[DocValueField], mapping: &Mapping) -> Result<Vec<HitField>, ShardError> {
    resolve_with(entries, mapping, &crate::custom_analysis::Defined(None))
}

/// As [`resolve`], with the normalizers the index defines for its keyword fields.
///
/// # Errors
///
/// As [`resolve`], and for a normalizer the index does not define.
pub fn resolve_with(
    entries: &[DocValueField],
    mapping: &Mapping,
    analysis: &crate::custom_analysis::Defined,
) -> Result<Vec<HitField>, ShardError> {
    // ALLOC: one field a distinct matched name, at most MAX_FIELDS.
    let mut out: Vec<HitField> = Vec::new();
    for entry in entries {
        let name = entry.field.as_str();
        // ALLOC: one name a matched field, as above.
        let mut names: Vec<&str> = if name.contains('*') {
            // ALLOC: one name a matched field, at most MAX_FIELDS.
            mapping.names().filter(|n| simple_match(name, n)).collect()
        } else {
            // ALLOC: one name.
            vec![name]
        };
        if name.contains('*') {
            // ALLOC: one index a name, as above.
            let mut order = Vec::new();
            java_hash_order(&names, &mut order);
            names = order
                .iter()
                .filter_map(|&i| names.get(i).copied())
                // ALLOC: the matched names once more, in order, as above.
                .collect();
        }
        for n in names {
            let Some(field) = mapping.get(n) else {
                continue;
            };
            let ty = source_type(n, field, (mapping, analysis), entry.format.as_deref())?;
            if out.iter().all(|f| f.name != n) {
                out.push(HitField {
                    // ALLOC: one name a distinct field, as above.
                    name: n.to_owned(),
                    kind: ValueKind::Source,
                    times: 1,
                    script: None,
                    source: Some(SourceFetch {
                        // ALLOC: one path a distinct field, as above.
                        path: field.fetch.parent.as_deref().unwrap_or(n).to_owned(),
                        ty,
                    }),
                    ltr: None,
                    slots: None,
                });
            }
        }
    }
    // ALLOC: one name a resolved field, as above.
    let names: Vec<&str> = out.iter().map(|f| f.name.as_str()).collect();
    // ALLOC: one index a resolved field, as above.
    let mut order = Vec::new();
    java_hash_order(&names, &mut order);
    // ALLOC: the resolved fields once more, in order, as above.
    Ok(order.iter().filter_map(|&i| out.get(i).cloned()).collect())
}

/// How the mapped field `name` reads, or the refusal `valueFetcher` gives.
fn source_type(
    name: &str,
    field: &crate::mapping::Field,
    (mapping, analysis): (&Mapping, &crate::custom_analysis::Defined),
    format: Option<&str>,
) -> Result<SourceType, ShardError> {
    // ALLOC: error path; one message.
    let refuse = |what: &str| unsupported(&format!("[fields] of the field [{name}] with {what},"));
    let no_format = |type_name: &str| {
        // ALLOC: error path; one message.
        bad_request(format!(
            "Field [{name}] of type [{type_name}] doesn't support formats."
        ))
    };
    let ty = match &field.ty {
        FieldType::GeoPoint => match format {
            None | Some("geojson") => SourceType::GeoPoint(GeoRead::of(field, false)),
            Some("wkt") => SourceType::GeoPoint(GeoRead::of(field, true)),
            // ALLOC: error path; one message.
            Some(other) => {
                return Err(bad_request(format!(
                    "Unrecognized geometry format [{other}]."
                )));
            }
        },
        FieldType::Unsupported(_) if field.normalizer.is_some() => {
            if format.is_some() {
                return Err(no_format("keyword"));
            }
            let name = field.normalizer.clone().unwrap_or_default();
            let registry = analysis.0.clone();
            if name != "lowercase"
                && !registry
                    .as_deref()
                    .is_some_and(|r| r.normalizer(&name).is_some())
            {
                return Err(refuse("a normalizer the index does not define"));
            }
            SourceType::Normalized(field.fetch.ignore_above, Normalize { name, registry })
        }
        other @ FieldType::Unsupported(_) => {
            // ALLOC: error path; one message.
            return Err(unsupported(&format!(
                "[fields] of the {} [{name}]",
                other.refusal_name()
            )));
        }
        FieldType::Text if format.is_some() => {
            // ALLOC: error path; one message.
            return Err(bad_request(format!(
                "Field [{name}] doesn't support formats."
            )));
        }
        FieldType::Keyword | FieldType::Wildcard if format.is_some() => {
            return Err(no_format(crate::mapping_types::type_name(&field.ty)));
        }
        FieldType::Int { name: ty, .. } if format.is_some() => return Err(no_format(ty)),
        FieldType::Long if format.is_some() => return Err(no_format("long")),
        FieldType::Double if format.is_some() => return Err(no_format("double")),
        FieldType::Float if format.is_some() => return Err(no_format("float")),
        FieldType::HalfFloat if format.is_some() => return Err(no_format("half_float")),
        FieldType::Scaled(_) if format.is_some() => return Err(no_format("scaled_float")),
        FieldType::Date if format.is_some() => return Err(unsupported("a [fields] format")),
        FieldType::Ip if format.is_some() => return Err(no_format("ip")),
        FieldType::Ip => SourceType::Ip,
        FieldType::Boolean if format.is_some() => return Err(no_format("boolean")),
        FieldType::Boolean => SourceType::Boolean,
        FieldType::Text => SourceType::Text,
        FieldType::Keyword | FieldType::Wildcard => SourceType::Keyword(field.fetch.ignore_above),
        FieldType::Int { min, max, .. } => SourceType::Int(*min, *max),
        FieldType::Long => SourceType::Long,
        FieldType::Double => SourceType::Double,
        FieldType::Float => SourceType::Float,
        FieldType::HalfFloat => SourceType::HalfFloat,
        FieldType::Scaled(bits) => SourceType::Scaled(*bits),
        FieldType::Date => SourceType::Date,
    };
    if field.fetch.ignore_malformed && !matches!(field.ty, FieldType::GeoPoint) {
        return Err(refuse("[ignore_malformed]"));
    }
    if let Some(option) = field.fetch.unserved {
        // ALLOC: error path; one message.
        return Err(refuse(&format!("[{option}]")));
    }
    // A geo point's fetcher reads only its own source path: the recorded
    // answer lists a `copy_to` target's own values, not the copied ones.
    if mapping.is_copy_target(name) && !matches!(field.ty, FieldType::GeoPoint) {
        return Err(refuse("a [copy_to] into it"));
    }
    Ok(ty)
}

/// One value, read as its field's mapper reads it.
pub(super) enum Out {
    Text(String),
    /// JSON written as it is.
    Raw(String),
    Number(i64),
    Double(f64),
    Float(f32),
    Date(i64),
}

/// `XContentMapValues.extractValue`'s result: a source value, or the results
/// of a list's elements.
pub(super) enum Found<'a> {
    Value(&'a Value<'a>),
    List(Vec<Found<'a>>),
}

/// `XContentMapValues.extractValue(pathElements, index, current, null)`.
fn extract<'a>(path: &[&str], index: usize, current: &'a Value<'a>) -> Option<Found<'a>> {
    if let Value::Array(items) = current {
        // ALLOC: one result an element, bounded by the stored source.
        return Some(Found::List(
            items
                .iter()
                .filter_map(|o| extract(path, index, o))
                // ALLOC: one result an element, bounded by the stored source.
                .collect(),
        ));
    }
    if index == path.len() {
        return (!matches!(current, Value::Null)).then_some(Found::Value(current));
    }
    let Value::Object(entries) = current else {
        return None;
    };
    let get = |key: &str| entries.iter().find(|(k, _)| *k == key).map(|(_, v)| v);
    // ALLOC: one key a path element, bounded by the path.
    let mut key = path.get(index).copied().unwrap_or_default().to_owned();
    let mut next = index.saturating_add(1);
    let mut value = get(&key);
    while value.is_none_or(|v| matches!(v, Value::Null)) && next != path.len() {
        key.push('.');
        key.push_str(path.get(next).copied().unwrap_or_default());
        value = get(&key);
        next = next.saturating_add(1);
    }
    let value = value?;
    extract(path, next, value)
}

/// `parseSourceValue` of one source value; none when the mapper skips it.
fn parse(ty: &SourceType, v: &Value<'_>) -> io::Result<Option<Out>> {
    Ok(match ty {
        SourceType::Text => Some(Out::Text(to_text(v)?)),
        SourceType::Keyword(above) => {
            let text = to_text(v)?;
            let units = i64::try_from(text.encode_utf16().count()).unwrap_or(i64::MAX);
            above.is_none_or(|a| units <= a).then_some(Out::Text(text))
        }
        SourceType::Normalized(above, normalize) => {
            let text = to_text(v)?;
            let units = i64::try_from(text.encode_utf16().count()).unwrap_or(i64::MAX);
            if above.is_some_and(|a| units > a) {
                return Ok(None);
            }
            Some(Out::Text(normalize.apply(&text)?))
        }
        SourceType::Int(min, max) => {
            if matches!(v, Value::Str("")) {
                return Ok(None);
            }
            let n = to_whole(v)?;
            if n < *min || n > *max {
                return Err(io::Error::other("a [fields] value out of range"));
            }
            Some(Out::Number(n))
        }
        SourceType::Long => {
            if matches!(v, Value::Str("")) {
                return Ok(None);
            }
            Some(Out::Number(to_whole(v)?))
        }
        SourceType::Double | SourceType::Float | SourceType::HalfFloat | SourceType::Scaled(_)
            if matches!(v, Value::Str("")) =>
        {
            return Ok(None);
        }
        SourceType::Double => Some(Out::Double(finite(to_double(v)?, "double")?)),
        SourceType::Float => Some(Out::Float(to_float(v)?)),
        SourceType::HalfFloat => Some(Out::Float(to_half(v)?)),
        SourceType::Scaled(bits) => {
            let factor = f64::from_bits(*bits);
            let d = finite(to_double(v)?, "scaled_float")?;
            // `Math.round(value * factor) / factor`.
            Some(Out::Double((d * factor + 0.5).floor() / factor))
        }
        SourceType::GeoPoint(_) => None,
        SourceType::Ip => {
            let text = to_text(v)?;
            let bytes = oss_doc::ip::parse(&text)
                .ok_or_else(|| io::Error::other("a [fields] value that is not an ip"))?;
            Some(Out::Text(oss_doc::ip::format(&bytes)))
        }
        // `BooleanFieldMapper.parseSourceValue`: `Booleans.parseBoolean`, empty false.
        SourceType::Boolean => {
            let truth = match v {
                Value::Bool(b) => *b,
                Value::Str("" | "false") => false,
                Value::Str("true") => true,
                _ => return Err(io::Error::other("a [fields] value that is not a boolean")),
            };
            // ALLOC: one word.
            Some(Out::Raw(truth.to_string()))
        }
        SourceType::Date => {
            let millis = parse_to_millis(&to_text(v)?, false)
                .map_err(|_| io::Error::other("a [fields] value that is not a date"))?;
            Some(Out::Date(millis))
        }
    })
}

/// `SourceValueFetcher.fetchValues` of `fetch` over the source object.
fn fetch(fetch: &SourceFetch, source: &Value<'_>) -> io::Result<Vec<Out>> {
    // ALLOC: one element a path segment, bounded by the field's name.
    let path: Vec<&str> = fetch.path.split('.').collect();
    let Some(found) = extract(&path, 0, source) else {
        // ALLOC: empty.
        return Ok(Vec::new());
    };
    if let SourceType::GeoPoint(read) = fetch.ty {
        return super::source_geo::values(&found, read);
    }
    // ALLOC: one value a source value of the field, bounded by the stored source.
    let mut values = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back(found);
    while let Some(next) = queue.pop_front() {
        match next {
            Found::List(items) => queue.extend(items),
            Found::Value(v) => values.extend(parse(&fetch.ty, v)?),
        }
    }
    Ok(values)
}

/// Writes the fields API's entries of `,"fields":{...}` for a hit whose
/// stored `_source` is `source`, opening the object at the first unless
/// `opened` says it is open; the caller closes it.
///
/// # Errors
///
/// A write failure, or a `_source` that is not a JSON object or holds a value
/// its field cannot read.
pub fn write_fields(
    out: &mut dyn Write,
    fields: &[HitField],
    source: &[u8],
    opened: &mut bool,
) -> io::Result<()> {
    if !fields.iter().any(|f| f.source.is_some()) {
        return Ok(());
    }
    // ALLOC: the source's tokens and text, bounded by the stored source,
    // which the caller reserved.
    let mut rec = Recorder::new(scratch_bytes(source.len()));
    let mut tokenizer = crate::dsl::source::tokenizer();
    tokenizer
        .feed(source, &mut rec)
        .map_err(|e| io::Error::other(e.into_failure().reason))?;
    tokenizer
        .finish(&mut rec)
        .map_err(|e| io::Error::other(e.into_failure().reason))?;
    let mut p = rec.parser();
    let Some(Kind::StartObject) = p.next_token() else {
        return Err(io::Error::other("a _source that is not a JSON object"));
    };
    let root = read(&mut p, Kind::StartObject);
    for field in fields {
        let Some(spec) = &field.source else { continue };
        let values = fetch(spec, &root)?;
        if values.is_empty() {
            continue;
        }
        out.write_all(if *opened { b"," } else { b",\"fields\":{" })?;
        *opened = true;
        write_json_str(out, &field.name)?;
        out.write_all(b":[")?;
        for (n, value) in values.iter().enumerate() {
            if n > 0 {
                out.write_all(b",")?;
            }
            match value {
                Out::Text(t) => write_json_str(out, t)?,
                Out::Raw(t) => out.write_all(t.as_bytes())?,
                Out::Number(n) => write!(out, "{n}")?,
                Out::Double(d) => out.write_all(crate::template::java_double(*d).as_bytes())?,
                Out::Float(f) => crate::response::write_java_float(out, *f)?,
                Out::Date(ms) => {
                    out.write_all(b"\"")?;
                    write_date(out, *ms)?;
                    out.write_all(b"\"")?;
                }
            }
        }
        out.write_all(b"]")?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "source_fields_tests.rs"]
mod tests;
