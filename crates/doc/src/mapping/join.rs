//! The `join` field of a mapping: its parameters, how it is written back
//! and merged, and the checks that it is alone and at the root.
//!
//! Ported from `ParentJoinFieldMapper` (modules/parent-join, OpenSearch
//! 3.10.0): its own `TypeParser`, not `ParametrizedFieldMapper`'s, reads
//! `eager_global_ordinals` and `relations` and leaves any other key for
//! `checkNoRemainingFields`; `doXContentBody` writes both, always;
//! `mergeOptions` refuses a removed parent or child, and a child or parent
//! turned into the other. `MetaJoinFieldMapper`'s `_parent_join` makes a
//! second join field a duplicate field.

use std::fmt::Write as _;

use super::error::MappingError;
use super::field::Leaf;
use super::json::{Json, write_str};
use super::params::{Value, java_class, java_package, named_bool};
use super::types::FieldType;
use super::{Mapper, Mapping};

/// Where `eager_global_ordinals` and `relations` sit in a join leaf's values.
const EAGER: usize = 0;
const RELATIONS: usize = 1;

/// The relations of a join field: each parent with its children.
pub fn relations_of(leaf: &Leaf) -> &[(String, Vec<String>)] {
    match leaf.values.get(RELATIONS) {
        Some(Value::Relations(r)) => r,
        _ => &[],
    }
}

/// `TypeParser.parse` and `Builder.build`'s `checkParentFields` for the
/// join field `name`.
pub(super) fn parse(name: &str, node: &[(String, Json)]) -> Result<Leaf, MappingError> {
    let mut leaf = Leaf::new(FieldType::Join);
    // ALLOC: mapping parse path; the keys the parser leaves, bounded by the mapping text.
    let mut left = Vec::new();
    for (key, value) in node {
        let (slot, parsed) = match key.as_str() {
            "type" => continue,
            "eager_global_ordinals" => (EAGER, Value::Bool(flag(key, value)?)),
            "relations" => (RELATIONS, Value::Relations(relations(value)?)),
            _ => {
                // ALLOC: as `left`.
                left.push((key.clone(), value.clone()));
                continue;
            }
        };
        if let Some(v) = leaf.values.get_mut(slot) {
            *v = parsed;
        }
    }
    if !left.is_empty() {
        return Err(super::geo::unsupported_parameters(name, &left));
    }
    let mut seen: Vec<&str> = Vec::new();
    let mut conflicts = Vec::new();
    for (_, children) in relations_of(&leaf) {
        for child in children {
            if seen.contains(&child.as_str()) {
                // ALLOC: error path; one line a conflict.
                conflicts.push(format!("[{child}] cannot have multiple parents"));
            } else {
                // ALLOC: mapping parse path; one entry a child.
                seen.push(child);
            }
        }
    }
    if !conflicts.is_empty() {
        // ALLOC: error path; one message.
        return Err(MappingError::illegal_argument(&format!(
            "invalid definition for join field [{name}]:\n[{}]",
            conflicts.join(", ")
        )));
    }
    Ok(leaf)
}

/// `XContentMapValues.nodeBooleanValue(value, key)`: `node.toString()`,
/// which a `null` fails.
fn flag(key: &str, node: &Json) -> Result<bool, MappingError> {
    if *node == Json::Null {
        return Err(MappingError::null_pointer(
            "Cannot invoke \"Object.toString()\" because \"node\" is null",
        ));
    }
    named_bool(key, node)
}

/// `relations`: a map of each parent to a child, or to an array of them,
/// read as `nodeMapValue` and `nodeStringArrayValue` read them.
pub(super) fn relations(node: &Json) -> Result<Vec<(String, Vec<String>)>, MappingError> {
    let Json::Obj(members) = node else {
        if *node == Json::Null {
            return Err(MappingError::null_pointer(
                "Cannot invoke \"Object.getClass()\" because \"node\" is null",
            ));
        }
        // ALLOC: error path; one message.
        return Err(MappingError::opensearch_parse(&format!(
            "relations should be a hash but was of type: class {}.{}",
            java_package(node),
            java_class(node)
        )));
    };
    // ALLOC: mapping parse path; one entry a parent, bounded by the mapping text.
    let mut out = Vec::with_capacity(members.len());
    for (parent, value) in members {
        let children = match value {
            Json::Arr(items) => {
                // ALLOC: mapping parse path; one name a child, bounded by the mapping text.
                let mut names = Vec::with_capacity(items.len());
                for item in items {
                    if *item == Json::Null {
                        // ALLOC: error path; one message.
                        return Err(MappingError::unsupported(&format!(
                            "a null child of [{parent}] in a join field"
                        )));
                    }
                    names.push(item.java_string());
                }
                java_set_order(names)
            }
            Json::Null => {
                return Err(MappingError::null_pointer(
                    "Cannot invoke \"Object.toString()\" because the return value of \"java.util.Map$Entry.getValue()\" is null",
                ));
            }
            // ALLOC: mapping parse path; one child.
            other => vec![other.java_string()],
        };
        // ALLOC: as `out`.
        out.push((parent.clone(), children));
    }
    Ok(out)
}

/// `new HashSet<>(Arrays.asList(names))`'s iteration order on the JDK
/// OpenSearch bundles (19 and later): distinct names by bucket of
/// `String.hashCode` spread by `HashMap.hash`, in the table
/// `HashMap.newHashMap(max(n, 12))` makes, `ceil(max(n, 12) / 0.75)` rounded
/// up to a power of two, and in insertion order within a bucket.
fn java_set_order(names: Vec<String>) -> Vec<String> {
    let len = u32::try_from(names.len()).unwrap_or(u32::MAX).max(12);
    // `(int) Math.ceil(n / 0.75)`, exact in integers.
    let wanted = len.saturating_mul(4).saturating_add(2).saturating_div(3);
    let mask = wanted
        .checked_next_power_of_two()
        .unwrap_or(1 << 30)
        .saturating_sub(1);
    // ALLOC: mapping parse path; one name a child.
    let mut distinct: Vec<(u32, String)> = Vec::with_capacity(names.len());
    for name in names {
        if !distinct.iter().any(|(_, n)| *n == name) {
            let h = java_hash(&name);
            distinct.push(((h ^ (h >> 16)) & mask, name));
        }
    }
    distinct.sort_by_key(|(bucket, _)| *bucket);
    distinct.into_iter().map(|(_, n)| n).collect()
}

/// `String.hashCode`, over UTF-16 units.
fn java_hash(s: &str) -> u32 {
    s.encode_utf16()
        .fold(0u32, |h, u| h.wrapping_mul(31).wrapping_add(u32::from(u)))
}

/// The fields the total-fields limit counts for `leaf` beside itself: its
/// multi-fields, or a join field's parent-id fields and `_parent_join`.
pub(super) fn fields_beside(leaf: &Leaf) -> usize {
    if leaf.ty() == FieldType::Join {
        relations_of(leaf).len().saturating_add(1)
    } else {
        leaf.multi_fields().len()
    }
}

/// `doXContentBody`'s `relations`: one child as a string, any other number
/// as an array.
pub(super) fn write_relations(relations: &[(String, Vec<String>)], out: &mut String) {
    out.push('{');
    for (n, (parent, children)) in relations.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        write_str(out, parent);
        out.push(':');
        if let [one] = children.as_slice() {
            write_str(out, one);
        } else {
            out.push('[');
            for (i, child) in children.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_str(out, child);
            }
            out.push(']');
        }
    }
    out.push('}');
}

/// `mergeOptions`: the update replaces the field unless it removes a
/// parent or a child, or names an existing child as a new parent or an
/// existing parent as a new child.
pub(super) fn merge(
    current: &Leaf,
    incoming: &Leaf,
    full_name: &str,
) -> Result<Leaf, MappingError> {
    let (now, next) = (relations_of(current), relations_of(incoming));
    let is_parent = |name: &str| now.iter().any(|(p, _)| p == name);
    let is_child = |name: &str| now.iter().any(|(_, c)| c.iter().any(|c| c == name));
    // ALLOC: error path; one line a conflict.
    let mut conflicts = String::new();
    let mut add = |line: std::fmt::Arguments<'_>| {
        if !conflicts.is_empty() {
            conflicts.push_str(", ");
        }
        let _ = conflicts.write_fmt(line);
    };
    for (parent, _) in now {
        if !next.iter().any(|(p, _)| p == parent) {
            add(format_args!(
                "cannot remove parent [{parent}] in join field [{full_name}]"
            ));
        }
    }
    for (parent, children) in next {
        match now.iter().find(|(p, _)| p == parent) {
            None => {
                if is_child(parent) {
                    add(format_args!(
                        "cannot create parent [{parent}] from an existing child"
                    ));
                }
                for child in children.iter().filter(|c| is_parent(c)) {
                    add(format_args!(
                        "cannot create child [{child}] from an existing parent"
                    ));
                }
            }
            Some((_, own)) => {
                for child in own.iter().filter(|c| !children.contains(c)) {
                    add(format_args!(
                        "cannot remove child [{child}] in join field [{full_name}]"
                    ));
                }
            }
        }
    }
    if !conflicts.is_empty() {
        // ALLOC: error path; one message.
        return Err(MappingError::illegal_argument(&format!(
            "Mapper for [{full_name}] conflicts with existing mapping:\n[{conflicts}]"
        )));
    }
    Ok(incoming.clone())
}

impl Mapping {
    /// `checkObjectOrNested` for each join field, and `MappingLookup`'s
    /// uniqueness of the fields a join field adds: at most one join field
    /// (`_parent_join`), at the root, and no other field named as one of its
    /// parent-id fields.
    pub(super) fn check_join(&self) -> Result<(), MappingError> {
        // ALLOC: mapping parse or merge path; one name a field.
        let mut names: Vec<String> = Vec::new();
        let mut joins: Vec<(String, &Leaf)> = Vec::new();
        self.root.walk("", &mut |name, mapper| {
            let Mapper::Leaf(leaf) = mapper else { return };
            let subs = leaf.multi_fields().iter().map(|(sub, l)| (Some(sub), l));
            for (sub, l) in std::iter::once((None, leaf)).chain(subs) {
                let full = sub.map_or_else(|| name.to_owned(), |s| super::join(name, s));
                if l.ty() == FieldType::Join {
                    // ALLOC: as `names`.
                    joins.push((full.clone(), l));
                }
                names.push(full);
            }
        });
        let mut seen = false;
        for (name, leaf) in joins {
            if name.contains('.') {
                // ALLOC: error path; one message.
                return Err(MappingError::illegal_argument(&format!(
                    "join field [{name}] cannot be added inside an object or in a multi-field"
                )));
            }
            if std::mem::replace(&mut seen, true) {
                return Err(MappingError::mapper_parsing(
                    "Field [_parent_join] is defined more than once",
                ));
            }
            for (parent, _) in relations_of(leaf) {
                // ALLOC: mapping parse or merge path; one name.
                let id_field = format!("{name}#{parent}");
                if names.contains(&id_field) {
                    // ALLOC: error path; one message.
                    return Err(MappingError::mapper_parsing(&format!(
                        "Field [{id_field}] is defined more than once"
                    )));
                }
            }
        }
        Ok(())
    }
}
