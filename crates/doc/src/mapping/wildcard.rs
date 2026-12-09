//! The `wildcard` fields of a mapping.

use super::Value;
use super::types::FieldType;
use super::{Mapping, MappingError, ParseOptions};

impl Mapping {
    /// Whether the mapping has a `wildcard` field.
    pub fn has_wildcard(&self) -> bool {
        self.leaves()
            .iter()
            .any(|(_, l)| matches!(l.ty(), FieldType::Wildcard))
    }

    /// A `wildcard` field is accepted for a new field only by a caller that
    /// serves it (`serverless.wildcard.enabled`), and never without doc values,
    /// which hold its trigram index. A field the previous mapping already
    /// has stays accepted, so an index created with the setting on keeps
    /// taking mapping updates after it is turned off.
    pub(super) fn check_wildcard(
        &self,
        options: ParseOptions,
        previous: Option<&Mapping>,
    ) -> Result<(), MappingError> {
        for (name, leaf) in self.leaves() {
            if !matches!(leaf.ty(), FieldType::Wildcard) {
                continue;
            }
            if !options.wildcard
                && !previous.is_some_and(|p| {
                    p.leaves()
                        .iter()
                        .any(|(n, l)| *n == name && matches!(l.ty(), FieldType::Wildcard))
                })
            {
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                return Err(MappingError::unsupported(&format!(
                    "field type [wildcard] on field [{name}]"
                )));
            }
            if matches!(leaf.get("doc_values"), Some(Value::Bool(false))) {
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                return Err(MappingError::unsupported(&format!(
                    "[doc_values] false on field [{name}] of type [wildcard]"
                )));
            }
        }
        Ok(())
    }
}
