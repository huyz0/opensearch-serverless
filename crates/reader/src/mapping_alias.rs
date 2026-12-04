//! Field aliases in the reader's mapping: the name each one resolves to.

use std::collections::BTreeSet;

use crate::mapping::{MAX_FIELDS, Mapping, MappingError};

impl Mapping {
    /// Records the field alias `name` for the path it names.
    pub(crate) fn alias(&mut self, name: &str, path: Option<&str>) -> Result<(), MappingError> {
        let Some(path) = path else {
            // ALLOC: error path; one message.
            return Err(MappingError(format!("alias [{name}] names no path")));
        };
        if self.aliases.len() >= MAX_FIELDS {
            // ALLOC: error path; one message.
            return Err(MappingError(format!("more than [{MAX_FIELDS}] fields")));
        }
        // ALLOC: one entry an alias, at most MAX_FIELDS.
        self.aliases.insert(name.to_owned(), path.to_owned());
        Ok(())
    }

    /// The path the field alias `name` names; none when `name` is not an alias.
    pub fn alias_target(&self, name: &str) -> Option<&str> {
        self.aliases.get(name).map(String::as_str)
    }

    /// Whether the mapping has any field alias.
    pub fn has_aliases(&self) -> bool {
        !self.aliases.is_empty()
    }

    /// The names of the field aliases.
    pub fn alias_names(&self) -> BTreeSet<&str> {
        // ALLOC: one entry an alias, at most MAX_FIELDS.
        self.aliases.keys().map(String::as_str).collect()
    }
}
