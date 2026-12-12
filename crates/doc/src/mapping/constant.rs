//! `constant_keyword`: a keyword field whose one value is in the mapping.
//!
//! Ported from `ConstantKeywordFieldMapper` (server, OpenSearch 3.10). The
//! field is a keyword here that every document carries with the mapping's
//! value, so each query a keyword answers is answered as the Java answers it
//! (every document matches the value, none matches another).

use super::error::MappingError;
use super::field::Leaf;
use super::json::Json;
use super::object::{Mapper, Object};
use super::types::FieldType;
use super::{Mapping, field::CONSTANT_KEYWORD};

impl Leaf {
    /// Reads a `constant_keyword` field: `value`, a string, and nothing else.
    pub(super) fn parse_constant(
        name: &str,
        node: &[(String, Json)],
        multi: bool,
    ) -> Result<Self, MappingError> {
        if multi {
            // ALLOC: mapping parse error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::unsupported(&format!(
                "a [{CONSTANT_KEYWORD}] multi-field [{name}]"
            )));
        }
        let Some((_, value)) = node.iter().find(|(k, _)| k == "value") else {
            // ALLOC: mapping parse error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::parse(&format!(
                "Field [{name}] is missing required parameter [value]"
            )));
        };
        let Json::Str(text) = value else {
            // ALLOC: mapping parse error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::parse(&format!(
                "Field [{name}] is expected to be a string value"
            )));
        };
        if let Some((key, _)) = node.iter().find(|(k, _)| k != "type" && k != "value") {
            // ALLOC: mapping parse error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::mapper_parsing(&format!(
                "unknown parameter [{key}] on mapper [{name}] of type [{CONSTANT_KEYWORD}]"
            )));
        }
        let mut leaf = Leaf::new(FieldType::Keyword);
        leaf.constant = Some(text.clone());
        Ok(leaf)
    }

    /// The value every document of a `constant_keyword` field has.
    pub fn constant(&self) -> Option<&str> {
        self.constant.as_deref()
    }
}

impl Mapping {
    /// A `constant_keyword` inside a `nested` object is not served: its value
    /// would have to be added to each nested document.
    pub(super) fn check_constant(&self) -> Result<(), MappingError> {
        fn under(object: &Object, name: &str, nested: bool) -> Result<(), MappingError> {
            for (child, mapper) in object.children() {
                match mapper {
                    Mapper::Leaf(leaf) if nested && leaf.constant().is_some() => {
                        // ALLOC: mapping parse error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                        return Err(MappingError::unsupported(&format!(
                            "a [{CONSTANT_KEYWORD}] field [{name}.{child}] inside a nested object"
                        )));
                    }
                    Mapper::Object(o) => {
                        // ALLOC: mapping parse path; one name an object.
                        under(o, &format!("{name}.{child}"), nested || o.nested)?;
                    }
                    _ => {}
                }
            }
            Ok(())
        }
        under(self.root(), "", false)
    }

    /// The `constant_keyword` fields of the mapping with their values.
    pub fn constants(&self) -> Vec<(String, String)> {
        // ALLOC: one entry a constant field, at most the mapping's field limit.
        self.leaves()
            .into_iter()
            .filter_map(|(name, leaf)| Some((name, leaf.constant()?.to_owned())))
            .collect()
    }
}
