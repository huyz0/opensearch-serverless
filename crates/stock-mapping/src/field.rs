//! A leaf field: `ParametrizedFieldMapper` with its builder's parse, merge
//! and `toXContent`, its multi-fields (`FieldMapper.MultiFields`) and its
//! `copy_to` (`FieldMapper.CopyTo`).

use oss_doc::mapping::json::{Json, java_cmp};

use crate::ctx::IndexContext;
use crate::error::{Failure, Result};
use crate::node::{self, Members};
use crate::param::{Param, Val};
use crate::types;
use crate::write::Out;

/// Where a field type writes a part of its body, when its order is not
/// parameters, then `fields`, then `copy_to`.
#[derive(Clone, Copy)]
pub(crate) enum Slot {
    /// The parameter at this place in the type's list.
    P(usize),
    /// The multi-fields.
    Fields,
    /// `copy_to`.
    CopyTo,
}

/// A type's `build` check over the field's simple name and values.
pub(crate) type BuildCheck = fn(&IndexContext, &str, &[Val]) -> Result<()>;

/// A field type's builder: its parameters, in `getParameters()` order.
pub(crate) struct TypeDef {
    /// The content type, `keyword` and so on.
    pub name: &'static str,
    /// Its parameters.
    pub params: &'static [Param],
    /// Its own write order (`TextFieldMapper.doXContentBody`), if any.
    pub order: Option<&'static [Slot]>,
    /// The checks its `build` makes, given its full name and values.
    pub build: Option<BuildCheck>,
    /// The field mappers it adds beside itself (a text field's phrase
    /// field), by the suffix of their full names; `MappingLookup` holds
    /// them as fields.
    pub extra_fields: fn(&[Val]) -> &'static [&'static str],
}

/// A leaf field.
#[derive(Clone, Debug)]
pub(crate) struct Field {
    /// Its name within its object.
    pub simple: String,
    /// Its path from the root.
    pub full: String,
    /// Its type.
    pub ty: &'static TypeDef,
    /// Its parameters' values, one per [`TypeDef::params`].
    pub values: Vec<Val>,
    /// Its multi-fields, by simple name (Java keeps a `HashMap`; written sorted).
    pub multi: Vec<Field>,
    /// The fields it copies to, in order.
    pub copy_to: Vec<String>,
}

impl std::fmt::Debug for TypeDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name)
    }
}

/// `ParametrizedFieldMapper.Builder.DEPRECATED_PARAMS`: parameters dropped
/// without effect from a type that does not declare them.
const DEPRECATED_PARAMS: &[&str] = &[
    "store",
    "meta",
    "boost",
    "index",
    "doc_values",
    "index_options",
    "similarity",
];

/// Joins a parent path and a name as `ContentPath.pathAsText` does.
pub(crate) fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        name.to_owned()
    } else {
        format!("{path}.{name}")
    }
}

impl Field {
    /// `TypeParser.parse`: reads the field `simple` of type
    /// `ty` under `path` from its members (without `type`).
    pub(crate) fn parse(
        ctx: &IndexContext,
        ty: &'static TypeDef,
        type_name: &str,
        simple: &str,
        path: &str,
        mut members: Members,
    ) -> Result<Self> {
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        let mut given: Vec<Option<Val>> = vec![None; ty.params.len()];
        let full = join(path, simple);
        let mut multi = Vec::new();
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        let mut copy_to = Vec::new();
        for (key, value) in members.drain(..) {
            if key == "fields" {
                for sub in parse_multi_fields(ctx, simple, &full, &value)? {
                    put_multi(&mut multi, sub);
                }
                continue;
            }
            if key == "copy_to" {
                copy_to = match &value {
                    Json::Arr(items) => items
                        .iter()
                        .map(|i| node::string(i, "copy_to"))
                        .collect::<Result<_>>()?,
                    // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
                    other => vec![node::string(other, "copy_to")?],
                };
                continue;
            }
            let Some(at) = ty.params.iter().position(|p| p.name == key) else {
                if DEPRECATED_PARAMS.contains(&key.as_str()) {
                    continue;
                }
                // ALLOC: error path; one message.
                return Err(Failure::parsing(format!(
                    "unknown parameter [{key}] on mapper [{simple}] of type [{type_name}]"
                )));
            };
            let param = &ty.params[at];
            if value == Json::Null && !param.accepts_null {
                // ALLOC: error path; one message.
                return Err(Failure::parsing(format!(
                    "[{key}] on mapper [{simple}] of type [{type_name}] must not have a [null] value"
                )));
            }
            given[at] = Some((param.parse)(ctx, simple, &value)?);
        }
        let values = resolve(ctx, ty, given);
        validate(ctx, ty, &values)?;
        Ok(Self {
            // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
            simple: simple.to_owned(),
            full,
            ty,
            values,
            multi,
            copy_to,
        })
    }

    /// `Builder.build`'s checks, which Java makes once the whole root is
    /// parsed: the field's own, then its multi-fields'.
    pub(crate) fn build(&self, ctx: &IndexContext) -> Result<()> {
        self.build_check(ctx)?;
        for sub in &self.multi {
            sub.build(ctx)?;
        }
        Ok(())
    }

    fn build_check(&self, ctx: &IndexContext) -> Result<()> {
        match self.ty.build {
            Some(check) => check(ctx, &self.simple, &self.values),
            None => Ok(()),
        }
    }

    /// `ParametrizedFieldMapper.merge`: the same type; each parameter
    /// updateable or unchanged; multi-fields added or merged by name;
    /// `copy_to` taken from `incoming`.
    pub(crate) fn merge(&self, ctx: &IndexContext, incoming: &Field) -> Result<Field> {
        if !std::ptr::eq(self.ty, incoming.ty) {
            // ALLOC: error path; one message.
            return Err(Failure::illegal(format!(
                "mapper [{}] cannot be changed from type [{}] to [{}]",
                self.full, self.ty.name, incoming.ty.name
            )));
        }
        let mut values = self.values.clone();
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        let mut conflicts = Vec::new();
        for (at, param) in self.ty.params.iter().enumerate() {
            let current = &self.values[at];
            let next = &incoming.values[at];
            let merged = match param.normalize {
                Some(f) => f(current, next),
                None => next.clone(),
            };
            if param.may_merge(current, &merged) {
                values[at] = merged;
            } else {
                // ALLOC: error path; one message.
                conflicts.push(format!(
                    "Cannot update parameter [{}] from [{}] to [{}]",
                    param.name,
                    param.conflict_text(current),
                    param.conflict_text(next)
                ));
            }
        }
        let mut multi = self.multi.clone();
        for sub in &incoming.multi {
            let merged = match multi.iter().find(|m| m.simple == sub.simple) {
                Some(existing) => existing.merge(ctx, sub)?,
                None => sub.clone(),
            };
            put_multi(&mut multi, merged);
        }
        validate(ctx, self.ty, &values)?;
        if !conflicts.is_empty() {
            // ALLOC: error path; one message.
            return Err(Failure::illegal(format!(
                "Mapper for [{}] conflicts with existing mapper:\n\t{}",
                self.full,
                conflicts.join("\n\t")
            )));
        }
        let merged = Field {
            simple: self.simple.clone(),
            full: self.full.clone(),
            ty: self.ty,
            values,
            multi,
            copy_to: incoming.copy_to.clone(),
        };
        merged.build_check(ctx)?;
        Ok(merged)
    }

    /// `FieldMapper.toXContent`: `"name":{"type":...}`.
    pub(crate) fn write(&self, ctx: &IndexContext, out: &mut Out) {
        out.key(&self.simple);
        out.begin_object();
        out.key("type");
        out.string(self.ty.name);
        match self.ty.order {
            Some(order) => {
                for slot in order {
                    match slot {
                        Slot::P(at) => self.ty.params[*at].write_if(ctx, *at, &self.values, out),
                        Slot::Fields => self.write_multi(ctx, out),
                        Slot::CopyTo => self.write_copy_to(out),
                    }
                }
            }
            None => {
                for (at, param) in self.ty.params.iter().enumerate() {
                    param.write_if(ctx, at, &self.values, out);
                }
                self.write_multi(ctx, out);
                self.write_copy_to(out);
            }
        }
        out.end_object();
    }

    fn write_multi(&self, ctx: &IndexContext, out: &mut Out) {
        if self.multi.is_empty() {
            return;
        }
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        let mut sorted: Vec<&Field> = self.multi.iter().collect();
        sorted.sort_by(|a, b| java_cmp(&a.full, &b.full));
        out.key("fields");
        out.begin_object();
        for sub in sorted {
            sub.write(ctx, out);
        }
        out.end_object();
    }

    fn write_copy_to(&self, out: &mut Out) {
        if self.copy_to.is_empty() {
            return;
        }
        out.key("copy_to");
        out.begin_array();
        for target in &self.copy_to {
            out.string(target);
        }
        out.end_array();
    }

    /// The value of the parameter `name`.
    pub(crate) fn value(&self, name: &str) -> Option<&Val> {
        let at = self.ty.params.iter().position(|p| p.name == name)?;
        self.values.get(at)
    }
}

/// Each parameter's value: given, or its default over the values before it.
fn resolve(ctx: &IndexContext, ty: &TypeDef, given: Vec<Option<Val>>) -> Vec<Val> {
    // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
    let mut values: Vec<Val> = Vec::with_capacity(given.len());
    for (param, v) in ty.params.iter().zip(given) {
        let v = match v {
            Some(v) => v,
            None => (param.default)(ctx, &values),
        };
        values.push(v);
    }
    values
}

fn validate(ctx: &IndexContext, ty: &TypeDef, values: &[Val]) -> Result<()> {
    for (param, v) in ty.params.iter().zip(values) {
        if let Some(check) = param.validate {
            check(ctx, v)?;
        }
    }
    Ok(())
}

/// Puts `sub` in place of the multi-field of its name, or adds it.
fn put_multi(multi: &mut Vec<Field>, sub: Field) {
    match multi.iter_mut().find(|m| m.simple == sub.simple) {
        Some(slot) => *slot = sub,
        None => multi.push(sub),
    }
}

/// `TypeParsers.parseMultiField`: the multi-fields of the field `name`
/// (whose path is `full`).
fn parse_multi_fields(
    ctx: &IndexContext,
    name: &str,
    full: &str,
    node: &Json,
) -> Result<Vec<Field>> {
    let entries = match node {
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        Json::Arr(items) if items.is_empty() => return Ok(Vec::new()),
        Json::Obj(entries) => entries,
        other => {
            // ALLOC: error path; one message.
            return Err(Failure::parsing(format!(
                "expected map for property [fields] on field [{}] or [fields] but got a class {}",
                node::text(other),
                node::class_full_name(other)
            )));
        }
    };
    // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
    let mut fields = Vec::with_capacity(entries.len());
    for (sub, value) in entries {
        if sub.contains('.') {
            // ALLOC: error path; one message.
            return Err(Failure::parsing(format!(
                "Field name [{sub}] which is a multi field of [{name}] cannot contain '.'"
            )));
        }
        let Json::Obj(members) = value else {
            // ALLOC: error path; one message.
            return Err(Failure::parsing(format!(
                "illegal field [{sub}], only fields can be specified inside fields"
            )));
        };
        let mut members = members.clone();
        let Some(type_node) = node::take(&mut members, "type").filter(|t| *t != Json::Null) else {
            // ALLOC: error path; one message.
            return Err(Failure::parsing(format!(
                "no type specified for property [{sub}]"
            )));
        };
        let type_name = node::text(&type_node);
        if matches!(type_name.as_str(), "object" | "nested" | "alias") {
            // ALLOC: error path; one message.
            return Err(Failure::parsing(format!(
                "Type [{type_name}] cannot be used in multi field"
            )));
        }
        let ty = types::leaf(&type_name)?;
        fields.push(Field::parse(ctx, ty, &type_name, sub, full, members)?);
    }
    Ok(fields)
}

#[cfg(test)]
#[path = "field_tests.rs"]
mod tests;
