//! Field aliases: a field that names another field's path.
//!
//! Ported from `FieldAliasMapper` and `MappingLookup.checkFieldAliases`
//! (server, OpenSearch 3.10): the `path` must name an existing field that is
//! not itself an alias and lies in the alias's `nested` scope.

use super::{FieldType, Leaf, Mapping, MappingError, Value};

/// The `nested` object that holds the field `name`, the longest one.
fn scope<'a>(nested: &'a [String], name: &str) -> Option<&'a str> {
    nested
        .iter()
        .filter(|n| {
            name.strip_prefix(n.as_str())
                .is_some_and(|rest| rest.starts_with('.'))
        })
        .max_by_key(|n| n.len())
        .map(String::as_str)
}

impl Mapping {
    /// The aliases of the mapping as `(alias, path)`.
    pub fn aliases(&self) -> Vec<(String, String)> {
        self.leaves()
            .into_iter()
            .filter(|(_, leaf)| leaf.ty() == FieldType::Alias)
            .filter_map(|(name, leaf)| {
                // ALLOC: one pair an alias, at most the total fields limit.
                let path = leaf.get("path").and_then(Value::text)?.to_owned();
                Some((name, path))
            })
            // ALLOC: as above.
            .collect()
    }

    /// Checks every alias's `path`.
    ///
    /// # Errors
    ///
    /// `Invalid [path] value [..] for field alias [..]: ...` as the Java words it.
    pub(super) fn check_aliases(&self) -> Result<(), MappingError> {
        let leaves = self.leaves();
        let nested = self.nested_paths();
        for (name, leaf) in &leaves {
            if leaf.ty() != FieldType::Alias {
                continue;
            }
            let path = leaf.get("path").and_then(Value::text).unwrap_or_default();
            let bad = |why: &str| {
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                MappingError::illegal_argument(&format!(
                    "Invalid [path] value [{path}] for field alias [{name}]: {why}"
                ))
            };
            let Some((_, target)) = leaves.iter().find(|(n, _)| n == path) else {
                return Err(bad(
                    "an alias must refer to an existing field in the mapping.",
                ));
            };
            if target.ty() == FieldType::Alias {
                return Err(bad("an alias cannot refer to another alias."));
            }
            if scope(&nested, name) != scope(&nested, path) {
                return Err(bad(
                    "an alias must have the same nested scope as its target. The alias scope is the same as its target's only when both are in the same nested object.",
                ));
            }
        }
        Ok(())
    }
}

impl Leaf {
    /// An alias must name a `path`.
    pub(super) fn check_alias_path(&self, name: &str) -> Result<(), MappingError> {
        if self
            .get("path")
            .and_then(Value::text)
            .is_none_or(str::is_empty)
        {
            // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::mapper_parsing(&format!(
                "The [path] property must be specified for field [{name}]."
            )));
        }
        Ok(())
    }
}
