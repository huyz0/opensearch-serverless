//! Merging an update into a leaf field.

use std::fmt::Write as _;

use super::error::MappingError;
use super::field::Leaf;
use super::json::java_cmp;
use super::params::{Merge, Value};
use super::types::FieldType;

/// Whether an update's value for a geo_point parameter was given: a flag it
/// did not set, or a `null_value` it did not give, leaves the current one.
fn incoming_set(next: &Value) -> bool {
    !matches!(next, Value::Explicit(_, false) | Value::Null)
}

impl Leaf {
    /// Merges `incoming` into this field as `ParametrizedFieldMapper.merge`
    /// does: same type, every parameter updateable or unchanged, multi-fields
    /// added or merged by name. `full_name` names it in messages.
    ///
    /// # Errors
    ///
    /// `IllegalArgumentException` with the Java's message for a changed type
    /// or a conflicting parameter.
    pub fn merge(&self, incoming: &Leaf, full_name: &str) -> Result<Leaf, MappingError> {
        if self.ty != incoming.ty || self.match_only != incoming.match_only {
            // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::illegal_argument(&format!(
                "mapper [{full_name}] cannot be changed from type [{}] to [{}]",
                self.type_name(),
                incoming.type_name()
            )));
        }
        if self.constant != incoming.constant {
            // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::illegal_argument(&format!(
                "Mapper for [{full_name}] conflicts with existing mapper:\n\tCannot update parameter [value] from [{}] to [{}]",
                self.constant.as_deref().unwrap_or_default(),
                incoming.constant.as_deref().unwrap_or_default()
            )));
        }
        if self.ty == FieldType::Join {
            return super::join::merge(self, incoming, full_name);
        }
        let mut merged = self.clone();
        if !incoming.copy_to.is_empty() {
            // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            merged.copy_to = incoming.copy_to.clone();
        }
        // ALLOC: error path; one line a conflicting parameter.
        let mut conflicts = String::new();
        // The geometry mapper's own merge: what the update leaves unset stays,
        // and a conflict is `mapper [x] has different [p] values`.
        let geo = matches!(self.ty, FieldType::GeoPoint | FieldType::GeoShape);
        let mut legacy = String::new();
        for (i, def) in self.ty.defs().iter().enumerate() {
            let (Some(current), Some(next)) = (self.values.get(i), incoming.values.get(i)) else {
                continue;
            };
            if geo && !incoming_set(next) {
                continue;
            }
            let ok = match def.merge {
                Merge::Updateable => true,
                Merge::Fixed => current == next,
                // Norms can be turned off, never back on.
                Merge::Norms => current.flag() || !next.flag(),
            };
            if ok {
                merged.values[i] = next.clone();
            } else if geo {
                if !legacy.is_empty() {
                    legacy.push_str(", ");
                }
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                let _ = write!(
                    legacy,
                    "mapper [{full_name}] has different [{}] values",
                    def.name
                );
                if def.name == "index" {
                    let _ = write!(
                        legacy,
                        ", mapper [{full_name}] has different [index_options] values"
                    );
                }
            } else {
                let _ = write!(
                    conflicts,
                    "\n\tCannot update parameter [{}] from [{}] to [{}]",
                    def.name,
                    current.conflict_text(),
                    next.conflict_text()
                );
            }
        }
        if !legacy.is_empty() {
            // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::illegal_argument(&format!(
                "Mapper for [{full_name}] conflicts with existing mapping:\n[{legacy}]"
            )));
        }
        if !conflicts.is_empty() {
            // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::illegal_argument(&format!(
                "Mapper for [{full_name}] conflicts with existing mapper:{conflicts}"
            )));
        }
        for (name, sub) in &incoming.fields {
            // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            let sub_full = format!("{full_name}.{name}");
            match merged.fields.iter_mut().find(|(n, _)| n == name) {
                Some((_, existing)) => *existing = existing.merge(sub, &sub_full)?,
                // ALLOC: one name a new multi-field; mapping-update path.
                None => merged.fields.push((name.clone(), sub.clone())),
            }
        }
        merged.fields.sort_by(|a, b| java_cmp(&a.0, &b.0));
        Ok(merged)
    }
}
