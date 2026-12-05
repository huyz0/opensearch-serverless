//! The built-in analyzers a `text` field names, checked at parse.

use super::{Leaf, MappingError, Value};

impl Leaf {
    /// A built-in analyzer reads and searches a field alike: a `search_analyzer`
    /// or `search_quote_analyzer` that differs from it, in either direction, is
    /// not served.
    pub(super) fn check_builtin_analyzers(&self, name: &str) -> Result<(), MappingError> {
        let text = |key: &str| self.get(key).and_then(Value::text);
        let index = text("analyzer").unwrap_or("default");
        for key in ["search_analyzer", "search_quote_analyzer"] {
            let search = text(key).unwrap_or(index);
            let same = search == index
                || (matches!(search, "default" | "standard")
                    && matches!(index, "default" | "standard"));
            let builtin = crate::lucene::builtin::is_builtin(index)
                || crate::lucene::builtin::is_builtin(search);
            if builtin && !same {
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                return Err(MappingError::unsupported(&format!(
                    "[{key}] [{search}] differing from the analyzer [{index}] on field [{name}]"
                )));
            }
        }
        Ok(())
    }
}
