//! The metadata field mappers a mapping may configure (`_source`,
//! `_routing`, `_data_stream_timestamp`, `_field_names`), the ones it may
//! not, and how `Mapping` merges and writes them.

use oss_doc::mapping::json::Json;

use crate::ctx::IndexContext;
use crate::error::{Failure, Result};
use crate::field::{Field, TypeDef};
use crate::node::{self, Members};
use crate::param::{Param, Val, explicit, parse_bool};
use crate::types::none;
use crate::write::Out;

/// Every metadata field's name in a stock distribution (the mapper-extras
/// module adds `_feature`), sorted as `Mapping` keeps them.
pub(crate) const NAMES: &[&str] = &[
    "_data_stream_timestamp",
    "_doc_count",
    "_feature",
    "_field_names",
    "_id",
    "_ignored",
    "_index",
    "_nested_path",
    "_routing",
    "_seq_no",
    "_source",
    "_version",
];

/// `Parameter.stringArrayParam`'s read: a list, each item's `toString`.
fn parse_strings(_: &IndexContext, _: &str, n: &Json) -> Result<Val> {
    match n {
        Json::Arr(items) if !items.contains(&Json::Null) => {
            // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
            Ok(Val::Strs(items.iter().map(node::text).collect()))
        }
        _ => Err(Failure::unsupported(
            "a metadata field list that is not a list of values",
        )),
    }
}

const fn strings(name: &'static str) -> Param {
    // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
    Param::new(name, |_, _| Val::Strs(Vec::new()), parse_strings)
}

const fn flag(name: &'static str, default: bool) -> Param {
    if default {
        Param::new(name, |_, _| Val::Bool(true), parse_bool)
    } else {
        Param::new(name, |_, _| Val::Bool(false), parse_bool)
    }
}

const fn meta_type(name: &'static str, params: &'static [Param]) -> TypeDef {
    TypeDef {
        name,
        params,
        order: None,
        build: None,
        extra_fields: none,
    }
}

static SOURCE: TypeDef = meta_type(
    "_source",
    &[
        flag("enabled", true),
        strings("includes"),
        strings("excludes"),
        flag("recovery_source_enabled", true),
        strings("recovery_source_includes"),
        strings("recovery_source_excludes"),
    ],
);

static ROUTING: TypeDef = meta_type("_routing", &[flag("required", false)]);

/// `DataStream.TimestampField`: a map's `name`.
fn parse_timestamp(_: &IndexContext, _: &str, n: &Json) -> Result<Val> {
    match n {
        Json::Obj(_) => match n.get("name") {
            Some(Json::Str(s)) => Ok(Val::Str(Some(s.clone()))),
            _ => Err(Failure::unsupported(
                "a [timestamp_field] without a string [name]",
            )),
        },
        _ => Err(Failure::unsupported(
            "a [timestamp_field] that is not an object",
        )),
    }
}

/// `TimestampField.toXContent`.
fn write_timestamp(name: &str, v: &Val, out: &mut Out) {
    out.key(name);
    out.begin_object();
    out.key("name");
    out.string(v.str().unwrap_or_default());
    out.end_object();
}

/// `Object.toString` of a `TimestampField`: class name and `hashCode`.
fn timestamp_text(v: &Val) -> String {
    let hash = 31i32.wrapping_add(crate::java_hash::string_hash(v.str().unwrap_or_default()));
    // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
    format!(
        "org.opensearch.cluster.metadata.DataStream$TimestampField@{:x}",
        hash.cast_unsigned()
    )
}

const TIMESTAMP: Param = {
    let mut p = Param::new(
        "timestamp_field",
        |_, _| Val::Str(Some("@timestamp".into())),
        parse_timestamp,
    );
    p.write = Some(write_timestamp);
    p.conflict = Some(timestamp_text);
    p
};

static DATA_STREAM: TypeDef = meta_type(
    "_data_stream_timestamp",
    &[flag("enabled", false), TIMESTAMP],
);

static FIELD_NAMES: TypeDef = meta_type(
    "_field_names",
    &[explicit("enabled", |_, _| Val::Explicit(true, false))],
);

/// The configurable metadata field `name`'s builder.
fn configurable(name: &str) -> Option<&'static TypeDef> {
    Some(match name {
        "_source" => &SOURCE,
        "_routing" => &ROUTING,
        "_data_stream_timestamp" => &DATA_STREAM,
        "_field_names" => &FIELD_NAMES,
        _ => return None,
    })
}

/// The configurable metadata fields of a mapping, by name; one not given
/// is its default (or the existing mapping's, which a merge keeps).
#[derive(Clone, Debug, Default)]
pub(crate) struct Metadata {
    fields: Vec<Field>,
}

impl Metadata {
    /// `DocumentMapperParser.parse`'s metadata loop: takes each metadata
    /// field from `mapping`, in order.
    pub(crate) fn parse(ctx: &IndexContext, mapping: &mut Members) -> Result<Self> {
        let mut metadata = Self::default();
        node::take_each(mapping, |name, value| {
            if !NAMES.contains(&name) {
                return Ok(false);
            }
            let field = parse_one(ctx, name, value)?;
            metadata.fields.retain(|f| f.simple != field.simple);
            metadata.fields.push(field);
            Ok(true)
        })?;
        Ok(metadata)
    }

    /// `Mapping.merge`'s metadata part: each field `incoming` gives is
    /// merged into this one's, or its default.
    pub(crate) fn merge(&self, ctx: &IndexContext, incoming: &Metadata) -> Result<Metadata> {
        let mut merged = self.clone();
        for field in &incoming.fields {
            let current = match merged.fields.iter().position(|f| f.simple == field.simple) {
                Some(at) => merged.fields.remove(at),
                // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
                None => Field::parse(ctx, field.ty, "null", &field.simple, "", Vec::new())?,
            };
            merged.fields.push(current.merge(ctx, field)?);
        }
        Ok(merged)
    }

    /// `MetadataFieldMapper.toXContent` of each, sorted by name: written
    /// only when some parameter is configured.
    pub(crate) fn write(&self, ctx: &IndexContext, out: &mut Out) {
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        let mut sorted: Vec<&Field> = self.fields.iter().collect();
        sorted.sort_by(|a, b| a.simple.cmp(&b.simple));
        for field in sorted {
            let ty = field.ty;
            let configured = ty
                .params
                .iter()
                .enumerate()
                .any(|(at, p)| field.values[at] != (p.default)(ctx, &field.values[..at]));
            if !configured {
                continue;
            }
            out.key(&field.simple);
            out.begin_object();
            for (at, p) in ty.params.iter().enumerate() {
                p.write_if(ctx, at, &field.values, out);
            }
            out.end_object();
        }
    }

    /// `_routing`'s `required`.
    pub(crate) fn routing_required(&self) -> bool {
        self.fields
            .iter()
            .find(|f| f.simple == "_routing")
            .and_then(|f| f.value("required"))
            .is_some_and(Val::flag)
    }
}

/// One metadata field's builder from its node.
fn parse_one(ctx: &IndexContext, name: &str, value: &Json) -> Result<Field> {
    let Json::Obj(members) = value else {
        return Err(Failure::illegal(
            "[_parent] must be an object containing [type]",
        ));
    };
    let Some(ty) = configurable(name) else {
        // ALLOC: error path; one message.
        return Err(Failure::parsing(format!("{name} is not configurable")));
    };
    if node::get(members, "fields").is_some() || node::get(members, "copy_to").is_some() {
        return Err(Failure::unsupported(format_args!(
            "[fields] or [copy_to] on [{name}]"
        )));
    }
    let mut members = members.clone();
    let type_name = match node::take(&mut members, "type") {
        Some(Json::Str(s)) => s,
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        None => "null".to_owned(),
        Some(_) => {
            return Err(Failure::unsupported(format_args!(
                "a [type] on [{name}] that is not a string"
            )));
        }
    };
    Field::parse(ctx, ty, &type_name, name, "", members)
}

#[cfg(test)]
#[path = "metadata_tests.rs"]
mod tests;
