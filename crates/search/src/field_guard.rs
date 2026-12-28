//! The check an include-list field view puts on a request once an index's
//! mapping is known: every field the request names must be one the caller
//! may see, or the request is refused. The hidden fields of an include list
//! are every mapped field it does not show, which only the mapping can say.

use oss_types::fields;

use crate::failure::Failure;
use crate::mapping::Mapping;
use crate::search_error::ShardError;

/// The longest token compared as a field name; a longer one is no field.
const MAX_TOKEN: usize = 512;

/// The include list of a caller's field view, and the names a request holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FieldGuard {
    /// The patterns the caller may see; each covers its children.
    pub include: Vec<String>,
    /// Every key and string of the request body and its field parameters,
    /// each once.
    pub tokens: Vec<String>,
}

impl FieldGuard {
    /// Refuses a request that names a mapped field `include` does not show,
    /// a parent path of one, a child path of one, or a wildcard that could
    /// stand for any of them. An unmapped name passes: it holds no values.
    ///
    /// # Errors
    /// `403 security_exception` naming no field.
    pub fn verify(&self, mapping: &Mapping) -> Result<(), ShardError> {
        if self.include.is_empty() {
            return Ok(());
        }
        // A field the list does not show; an alias that is not shown or names
        // one that is not; a `copy_to` target, whose values come from fields
        // this view cannot tell apart.
        let shown = |name: &str| fields::visible(&self.include, &[], name);
        // ALLOC: one name a hidden field, at most the mapping's field limit.
        let mut hidden: Vec<&str> = mapping.names().filter(|n| !shown(n)).collect();
        hidden.extend(
            mapping
                .alias_targets()
                .filter(|(alias, target)| !shown(alias) || !shown(target))
                .map(|(alias, _)| alias),
        );
        hidden.extend(mapping.copy_target_names());
        for token in &self.tokens {
            let wild = token.contains(['*', '?']);
            if token.len() > MAX_TOKEN && !wild {
                continue;
            }
            if (wild && token.len() > MAX_TOKEN) || hidden.iter().any(|h| fields::names(h, token)) {
                return Err(refused());
            }
        }
        Ok(())
    }
}

fn refused() -> ShardError {
    ShardError {
        status: 403,
        failure: Failure::plain(
            "security_exception",
            "no permissions with the field-level security applied to this action",
        ),
    }
}

#[cfg(test)]
#[path = "field_guard_tests.rs"]
mod tests;
