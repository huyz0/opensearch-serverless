//! The `binary` fields of a mapping.

use super::Value;
use super::types::FieldType;
use super::{Mapping, MappingError};

impl Mapping {
    /// A `binary` field keeps its value in `_source` alone: it is not
    /// searchable, and `doc_values` and `store` (which would write the bytes
    /// as a field) are refused as unsupported.
    pub(super) fn check_binary(&self) -> Result<(), MappingError> {
        for (name, leaf) in self.leaves() {
            if !matches!(leaf.ty(), FieldType::Binary) {
                continue;
            }
            for param in ["doc_values", "store"] {
                if leaf.get(param).is_some_and(Value::flag) {
                    // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                    return Err(MappingError::unsupported(&format!(
                        "[{param}] true on field [{name}] of type [binary]"
                    )));
                }
            }
        }
        Ok(())
    }
}
