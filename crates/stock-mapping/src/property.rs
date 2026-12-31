//! One member of an object's `properties`, as `parseProperties` reads it:
//! its type named or derived, its type parser, and the objects its dotted
//! name implies.

use oss_doc::mapping::json::Json;

use crate::ctx::IndexContext;
use crate::error::{Failure, Result};
use crate::field::{Field, join};
use crate::node::{self, Members};
use crate::object::{Mapper, Object};
use crate::types;

/// One member of `properties`: its type named or derived, its parser, the
/// objects its dotted name implies, and nothing left unread.
pub(crate) fn parse(
    ctx: &IndexContext,
    name: &str,
    path: &str,
    mut prop: Members,
) -> Result<Mapper> {
    let type_name = match node::get(&prop, "type").filter(|t| **t != Json::Null) {
        Some(t) => node::text(t),
        None if node::get(&prop, "properties").is_some_and(|p| *p != Json::Null) => "object".into(),
        None if prop.len() == 1
            && node::get(&prop, "enabled").is_some_and(|e| *e != Json::Null) =>
        {
            "object".into()
        }
        None => {
            // ALLOC: error path; one message.
            return Err(Failure::parsing(format!(
                "No type specified for field [{name}]"
            )));
        }
    };
    // `String.split("\\.")`: trailing empty parts dropped.
    // ALLOC: one part a dot of the name, bounded by the mapping source.
    let mut parts: Vec<&str> = name.split('.').collect();
    let kept = parts
        .iter()
        .rposition(|p| !p.is_empty())
        .map_or(0, |at| at.saturating_add(1));
    parts.truncate(kept);
    let Some((leaf, parents)) = parts.split_last() else {
        if name.is_empty() {
            return Err(Failure::unsupported("an empty field name"));
        }
        // ALLOC: error path; one message.
        return Err(Failure::parsing(format!("Invalid field name {name}")));
    };
    if parts.contains(&"") {
        // Java builds a mapper with an empty name and fails only then, or
        // not at all; which, the port does not follow.
        return Err(Failure::unsupported(format_args!(
            "the field name [{name}], which has an empty part"
        )));
    }
    // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
    let mut leaf_path = path.to_owned();
    for p in parents {
        leaf_path = join(&leaf_path, p);
    }
    let mut mapper = if type_name == "object" || type_name == "nested" {
        let object = Object::parse(ctx, leaf, &leaf_path, &mut prop)?;
        node::take(&mut prop, "type");
        node::check_field_remaining(name, &prop)?;
        Mapper::Object(object)
    } else {
        let ty = types::leaf(&type_name)?;
        node::take(&mut prop, "type");
        Mapper::Field(Field::parse(ctx, ty, &type_name, leaf, &leaf_path, prop)?)
    };
    for (depth, p) in parents.iter().enumerate().rev() {
        let parent_path = parents[..depth]
            .iter()
            // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
            .fold(path.to_owned(), |acc, q| join(&acc, q));
        let mut intermediate = Object::plain(p, join(&parent_path, p));
        intermediate.mappers.push(mapper);
        mapper = Mapper::Object(intermediate);
    }
    Ok(mapper)
}
