//! A nested object read into a document of its own.

use crate::mapping::MappingError;

use super::NestedDocument;
use super::walk::{Parser, Scope};

/// `index.mapping.nested_objects.limit`'s default.
const NESTED_OBJECTS_LIMIT: usize = 10_000;

impl<'m> Parser<'m, '_> {
    /// A nested object after its `{`: its fields leave the document's and
    /// become a document of their own (`nestedContext`, `addDoc`).
    pub(super) fn nested_object(&mut self, scope: Scope<'m>) -> Result<(), MappingError> {
        let start = self.out.fields.len();
        self.inner_object(scope)?;
        if self.out.nested.len() >= NESTED_OBJECTS_LIMIT {
            return Err(MappingError::mapper_parsing(&format!(
                "The number of nested documents has exceeded the allowed limit of [{NESTED_OBJECTS_LIMIT}]. This limit can be set by changing the [index.mapping.nested_objects.limit] index level setting."
            )));
        }
        // ALLOC: one entry a nested object, at most the nested objects limit; its fields are moved, not copied.
        self.out.nested.push(NestedDocument {
            path: self.path_text(),
            fields: self.out.fields.split_off(start),
        });
        Ok(())
    }
}
