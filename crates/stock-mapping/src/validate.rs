//! The checks a mapping passes before Java takes it: the type name
//! (`MapperService.validateTypeName`), the names `MappingLookup` refuses,
//! `DocumentMapper.validate` (`copy_to`, partitioned routing, index sort)
//! and `MappingLookup.checkLimits`.
//!
//! Where Java reports the first failure in `HashMap` order, so does this.
//! Where Java walks an object's own hash trie, the port walks its children
//! in source order, or sorted by name for `copy_to`; that only decides
//! which of two failures at once is reported.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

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
        // ALLOC: error path; one message.
        return invalid(format!(
            "mapping type name [{name}] is too long; limit is length 255 but was [{units}]"
        ));
    }
    if name.starts_with('_') && name != SINGLE_MAPPING_NAME {
        // ALLOC: error path; one message.
        return invalid(format!(
            "mapping type name [{name}] can't start with '_' unless it is called [{SINGLE_MAPPING_NAME}]"
        ));
    }
    if name.contains('#') {
        // ALLOC: error path; one message.
        return invalid(format!(
            "mapping type name [{name}] should not include '#' in it"
        ));
    }
    if name.contains(',') {
        // ALLOC: error path; one message.
        return invalid(format!(
            "mapping type name [{name}] should not include ',' in it"
        ));
    }
    if name.starts_with('.') {
        // ALLOC: error path; one message.
        return Err(Failure::illegal(format!(
            "mapping type name [{name}] must not start with a '.'"
        )));
    }
    Ok(())
}

/// Metadata fields that plugins of a stock distribution add (mapper-size's
/// `_size`): whether the cluster has them is not known here, so a root
/// field of that name is refused rather than guessed.
const PLUGIN_NAMES: &[&str] = &["_size"];

/// `MappingLookup`'s constructor: every field (the metadata fields first,
/// then each field with its multi-fields and the fields it adds) must be
/// neither an object's path nor a name seen before.
pub(crate) fn lookup(mapping: &Mapping) -> Result<()> {
    let root = &mapping.root.object;
    if let Some(m) = root
        .mappers
        .iter()
        .find(|m| PLUGIN_NAMES.contains(&m.simple()))
    {
        return Err(Failure::unsupported(format_args!(
            "a root field named as the plugin metadata field [{}]",
            m.simple()
        )));
    }
    // ALLOC: one entry per object and field of a mapping the source size bounds.
    let mut objects = HashSet::new();
    collect_objects(root, &mut objects);
    let mut fields: HashSet<Cow<'_, str>> = HashSet::new();
    for name in NAMES {
        claim(Cow::Borrowed(name), &objects, &mut fields)?;
    }
    claim_fields(root, &objects, &mut fields)
}

fn collect_objects<'a>(object: &'a Object, objects: &mut HashSet<&'a str>) {
    for m in &object.mappers {
        if let Mapper::Object(o) = m {
            objects.insert(o.full.as_str());
            collect_objects(o, objects);
        }
    }
}

fn claim_fields<'a>(
    object: &'a Object,
    objects: &HashSet<&str>,
    fields: &mut HashSet<Cow<'a, str>>,
) -> Result<()> {
    for m in &object.mappers {
        match m {
            Mapper::Object(o) => claim_fields(o, objects, fields)?,
            Mapper::Field(f) => claim_field(f, objects, fields)?,
        }
    }
    Ok(())
}

fn claim_field<'a>(
    field: &'a Field,
    objects: &HashSet<&str>,
    fields: &mut HashSet<Cow<'a, str>>,
) -> Result<()> {
    claim(Cow::Borrowed(&field.full), objects, fields)?;
    for sub in &field.multi {
        claim_field(sub, objects, fields)?;
    }
    for suffix in (field.ty.extra_fields)(&field.values) {
        // ALLOC: one name per added field, at most one per text field.
        claim(
            Cow::Owned(format!("{}{suffix}", field.full)),
            objects,
            fields,
        )?;
    }
    Ok(())
}

fn claim<'a>(
    name: Cow<'a, str>,
    objects: &HashSet<&str>,
    fields: &mut HashSet<Cow<'a, str>>,
) -> Result<()> {
    if objects.contains(name.as_ref()) {
        // ALLOC: error path; one message.
        return Err(Failure::parsing(format!(
            "Field [{name}] is defined both as an object and a field"
        )));
    }
    if fields.contains(&name) {
        // ALLOC: error path; one message.
        return Err(Failure::parsing(format!(
            "Field [{name}] is defined more than once"
        )));
    }
    fields.insert(name);
    Ok(())
}

/// The mapping's objects and fields, as `MappingLookup` holds them.
struct Lookup<'a> {
    objects: Vec<&'a Object>,
    fields: Vec<&'a Field>,
    by_path: HashMap<&'a str, &'a Object>,
    field_paths: HashSet<&'a str>,
}

impl<'a> Lookup<'a> {
    fn of(root: &'a Object) -> Self {
        let mut lookup = Self {
            // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
            objects: Vec::new(),
            fields: Vec::new(),
            by_path: HashMap::new(),
            field_paths: HashSet::new(),
        };
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        lookup.collect(root);
        lookup
    }

    fn collect(&mut self, object: &'a Object) {
        for m in &object.mappers {
            match m {
                Mapper::Object(o) => {
                    self.objects.push(o);
                    self.by_path.insert(&o.full, o);
                    // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
                    self.collect(o);
                }
                Mapper::Field(f) => self.collect_field(f),
            }
        }
    }

    fn collect_field(&mut self, field: &'a Field) {
        self.fields.push(field);
        self.field_paths.insert(&field.full);
        for sub in &field.multi {
            self.collect_field(sub);
        }
    }

    fn object(&self, path: &str) -> Option<&'a Object> {
        self.by_path.get(path).copied()
    }

    fn is_field(&self, path: &str) -> bool {
        self.field_paths.contains(path)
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
        // ALLOC: error path; one message.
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
                // ALLOC: error path; one message.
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
    // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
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
            // ALLOC: error path; one message.
            return Err(Failure::illegal(format!(
                "[copy_to] may not be used to copy from a multi-field: [{}]",
                field.full
            )));
        }
        let source = lookup.nested_scope(&field.full);
        for target in &field.copy_to {
            if lookup.is_multi_field(target) {
                // ALLOC: error path; one message.
                return Err(Failure::illegal(format!(
                    "[copy_to] may not be used to copy to a multi-field: [{target}]"
                )));
            }
            if lookup.object(target).is_some() {
                // ALLOC: error path; one message.
                return Err(Failure::illegal(format!(
                    "Cannot copy to field [{target}] since it is mapped as an object"
                )));
            }
            let scope = lookup.nested_scope(target);
            let ok = match (source, scope) {
                // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
                (Some(s), Some(t)) => s == t || s.starts_with(&format!("{t}.")),
                (_, t) => t.is_none(),
            };
            if !ok {
                // ALLOC: error path; one message.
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
        .map(|f| (f.ty.extra_fields)(&f.values).len().saturating_add(1))
        .sum();
    let total = i64::try_from(field_count.saturating_add(lookup.objects.len())).unwrap_or(i64::MAX);
    if total > limits.total_fields {
        // ALLOC: error path; one message.
        return Err(Failure::illegal(format!(
            "Limit of total fields [{}] has been exceeded",
            limits.total_fields
        )));
    }
    let mut objects: Vec<(String, &Object)> = lookup
        .objects
        .iter()
        .map(|o| (o.full.clone(), *o))
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        .collect();
    java_hash::order(&mut objects, java_hash::Built::Puts)?;
    for (path, _) in &objects {
        let depth = i64::try_from(path.matches('.').count())
            .unwrap_or(i64::MAX)
            .saturating_add(2);
        if depth > limits.depth {
            // ALLOC: error path; one message.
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
        // ALLOC: error path; one message.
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
        // ALLOC: error path; one message.
        Err(Failure::illegal(format!(
            "Field name [{name}] is longer than the limit of [{limit}] characters"
        )))
    };
    for (_, o) in objects {
        if too_long(&o.simple) {
            return refuse(&o.simple);
        }
    }
    // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
    let mut fields: Vec<(String, &str)> = NAMES.iter().map(|n| ((*n).to_owned(), *n)).collect();
    fields.extend(
        lookup
            .fields
            .iter()
            .map(|f| (f.full.clone(), f.simple.as_str())),
    );
    java_hash::order(&mut fields, java_hash::Built::Puts)?;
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
