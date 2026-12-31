//! The checks a mapping passes before Java takes it: the type name
//! (`MapperService.validateTypeName`), the names `MappingLookup` refuses,
//! `DocumentMapper.validate` (`copy_to`, partitioned routing, index sort)
//! and `MappingLookup.checkLimits`.
//!
//! Where Java reports the first failure in `HashMap` order, so does this;
//! the children of an object are visited sorted by name, where Java walks
//! its own hash trie (which only decides between two failures at once).

use crate::ctx::IndexContext;
use crate::error::{Failure, Kind, Result};
use crate::field::Field;
use crate::java_hash;
use crate::mapping::{Mapping, SINGLE_MAPPING_NAME};
use crate::metadata::NAMES;
use crate::object::{Mapper, Object};

/// `MapperService.validateTypeName`.
pub(crate) fn type_name(name: &str) -> Result<()> {
    let invalid = |m: String| Err(Failure::new(Kind::InvalidTypeName, m));
    let units = name.encode_utf16().count();
    if units == 0 {
        return invalid("mapping type name is empty".into());
    }
    if units > 255 {
        return invalid(format!(
            "mapping type name [{name}] is too long; limit is length 255 but was [{units}]"
        ));
    }
    if name.starts_with('_') && name != SINGLE_MAPPING_NAME {
        return invalid(format!(
            "mapping type name [{name}] can't start with '_' unless it is called [{SINGLE_MAPPING_NAME}]"
        ));
    }
    if name.contains('#') {
        return invalid(format!(
            "mapping type name [{name}] should not include '#' in it"
        ));
    }
    if name.contains(',') {
        return invalid(format!(
            "mapping type name [{name}] should not include ',' in it"
        ));
    }
    if name.starts_with('.') {
        return Err(Failure::illegal(format!(
            "mapping type name [{name}] must not start with a '.'"
        )));
    }
    Ok(())
}

/// `MappingLookup`'s constructor: a root child named as a metadata field.
pub(crate) fn lookup(mapping: &Mapping) -> Result<()> {
    let clash =
        |want_object: bool| {
            mapping.root.mappers().iter().find(|m| {
                NAMES.contains(&m.simple()) && matches!(m, Mapper::Object(_)) == want_object
            })
        };
    if let Some(m) = clash(true) {
        return Err(Failure::parsing(format!(
            "Field [{}] is defined both as an object and a field",
            m.full()
        )));
    }
    if let Some(m) = clash(false) {
        return Err(Failure::parsing(format!(
            "Field [{}] is defined more than once",
            m.full()
        )));
    }
    Ok(())
}

/// The mapping's objects and fields, as `MappingLookup` holds them.
struct Lookup<'a> {
    objects: Vec<&'a Object>,
    fields: Vec<&'a Field>,
}

impl<'a> Lookup<'a> {
    fn of(root: &'a Object) -> Self {
        let mut lookup = Self {
            objects: Vec::new(),
            fields: Vec::new(),
        };
        lookup.collect(root);
        lookup
    }

    fn collect(&mut self, object: &'a Object) {
        for m in &object.mappers {
            match m {
                Mapper::Object(o) => {
                    self.objects.push(o);
                    self.collect(o);
                }
                Mapper::Field(f) => self.collect_field(f),
            }
        }
    }

    fn collect_field(&mut self, field: &'a Field) {
        self.fields.push(field);
        for sub in &field.multi {
            self.collect_field(sub);
        }
    }

    fn object(&self, path: &str) -> Option<&'a Object> {
        self.objects.iter().copied().find(|o| o.full == path)
    }

    fn is_field(&self, path: &str) -> bool {
        self.fields.iter().any(|f| f.full == path)
    }

    /// `isMultiField`: the parent path is a field.
    fn is_multi_field(&self, path: &str) -> bool {
        parent(path).is_some_and(|p| self.is_field(p))
    }

    /// `getNestedScope`: the nearest nested object above `path`.
    fn nested_scope(&self, path: &'a str) -> Option<&'a str> {
        let mut at = parent(path);
        while let Some(p) = at {
            if self.object(p).is_some_and(|o| o.nested.is_some()) {
                return Some(p);
            }
            at = parent(p);
        }
        None
    }
}

fn parent(path: &str) -> Option<&str> {
    path.rfind('.').map(|i| &path[..i])
}

/// `DocumentMapper.validate`: `copy_to`, then the partitioned index's
/// routing, then the index sort, then (for an update) the limits.
pub(crate) fn document(ctx: &IndexContext, mapping: &Mapping, check_limits: bool) -> Result<()> {
    let lookup = Lookup::of(&mapping.root.object);
    copy_to(&lookup, &mapping.root.object)?;
    if ctx.partitioned && !mapping.metadata.routing_required() {
        return Err(Failure::illegal(format!(
            "mapping type [{}] must have routing required for partitioned index [{}]",
            mapping.type_name(),
            ctx.index
        )));
    }
    let has_nested = lookup.objects.iter().any(|o| o.nested.is_some());
    if !ctx.sort_fields.is_empty() && has_nested {
        if ctx.created_before_3_2 {
            return Err(Failure::illegal(
                "cannot have nested fields when index sort is activated",
            ));
        }
        for sort in &ctx.sort_fields {
            if lookup.is_field(sort)
                && lookup
                    .nested_scope(sort)
                    .is_some_and(|s| Some(s) == parent(sort))
            {
                return Err(Failure::illegal(format!(
                    "index sorting on nested fields is not supported: found nested sort field [{sort}] in [{}]",
                    ctx.index
                )));
            }
        }
    }
    if check_limits {
        limits(ctx, &lookup)?;
    }
    Ok(())
}

/// `ObjectMapper.validate` then `FieldMapper.validate` below `object`.
fn copy_to(lookup: &Lookup<'_>, object: &Object) -> Result<()> {
    let mut sorted: Vec<&Mapper> = object.mappers.iter().collect();
    sorted.sort_by(|a, b| a.simple().cmp(b.simple()));
    for m in sorted {
        match m {
            Mapper::Object(o) => copy_to(lookup, o)?,
            Mapper::Field(f) => field_copy_to(lookup, f)?,
        }
    }
    Ok(())
}

fn field_copy_to(lookup: &Lookup<'_>, field: &Field) -> Result<()> {
    if !field.copy_to.is_empty() {
        if lookup.is_multi_field(&field.full) {
            return Err(Failure::illegal(format!(
                "[copy_to] may not be used to copy from a multi-field: [{}]",
                field.full
            )));
        }
        let source = lookup.nested_scope(&field.full);
        for target in &field.copy_to {
            if lookup.is_multi_field(target) {
                return Err(Failure::illegal(format!(
                    "[copy_to] may not be used to copy to a multi-field: [{target}]"
                )));
            }
            if lookup.object(target).is_some() {
                return Err(Failure::illegal(format!(
                    "Cannot copy to field [{target}] since it is mapped as an object"
                )));
            }
            let scope = lookup.nested_scope(target);
            let ok = match (source, scope) {
                (Some(s), Some(t)) => s == t || s.starts_with(&format!("{t}.")),
                (_, t) => t.is_none(),
            };
            if !ok {
                return Err(Failure::illegal(format!(
                    "Illegal combination of [copy_to] and [nested] mappings: [copy_to] may only copy data to the current \
                     nested document or any of its parents, however one [copy_to] directive is trying to copy data from \
                     nested object [{}] to [{}]",
                    source.unwrap_or("null"),
                    scope.unwrap_or("null")
                )));
            }
        }
    }
    for sub in &field.multi {
        field_copy_to(lookup, sub)?;
    }
    Ok(())
}

/// `MappingLookup.checkLimits`: total fields, depth, name length, nested.
fn limits(ctx: &IndexContext, lookup: &Lookup<'_>) -> Result<()> {
    let limits = &ctx.limits;
    let field_count: usize = lookup
        .fields
        .iter()
        .map(|f| (f.ty.extra_fields)(&f.values).saturating_add(1))
        .sum();
    let total = i64::try_from(field_count.saturating_add(lookup.objects.len())).unwrap_or(i64::MAX);
    if total > limits.total_fields {
        return Err(Failure::illegal(format!(
            "Limit of total fields [{}] has been exceeded",
            limits.total_fields
        )));
    }
    let mut objects: Vec<(String, &Object)> = lookup
        .objects
        .iter()
        .map(|o| (o.full.clone(), *o))
        .collect();
    java_hash::order(&mut objects, java_hash::Built::Puts);
    for (path, _) in &objects {
        let depth = i64::try_from(path.matches('.').count())
            .unwrap_or(i64::MAX)
            .saturating_add(2);
        if depth > limits.depth {
            return Err(Failure::illegal(format!(
                "Limit of mapping depth [{}] has been exceeded due to object field [{path}]",
                limits.depth
            )));
        }
    }
    name_lengths(ctx, lookup, &objects)?;
    let nested = i64::try_from(lookup.objects.iter().filter(|o| o.nested.is_some()).count())
        .unwrap_or(i64::MAX);
    if nested > limits.nested_fields {
        return Err(Failure::illegal(format!(
            "Limit of nested fields [{}] has been exceeded",
            limits.nested_fields
        )));
    }
    Ok(())
}

/// `checkFieldNameLengthLimit`: objects, then fields (metadata fields
/// among them), each in `HashMap` order.
fn name_lengths(
    ctx: &IndexContext,
    lookup: &Lookup<'_>,
    objects: &[(String, &Object)],
) -> Result<()> {
    let limit = ctx.limits.field_name_length;
    let too_long =
        |name: &str| i64::try_from(name.encode_utf16().count()).unwrap_or(i64::MAX) > limit;
    let refuse = |name: &str| {
        Err(Failure::illegal(format!(
            "Field name [{name}] is longer than the limit of [{limit}] characters"
        )))
    };
    for (_, o) in objects {
        if too_long(&o.simple) {
            return refuse(&o.simple);
        }
    }
    let mut fields: Vec<(String, &str)> = NAMES.iter().map(|n| ((*n).to_owned(), *n)).collect();
    fields.extend(
        lookup
            .fields
            .iter()
            .map(|f| (f.full.clone(), f.simple.as_str())),
    );
    java_hash::order(&mut fields, java_hash::Built::Puts);
    for (_, simple) in fields {
        if too_long(simple) {
            return refuse(simple);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "validate_tests.rs"]
mod tests;
