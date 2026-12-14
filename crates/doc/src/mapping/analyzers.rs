//! The built-in analyzers a `text` field names, checked at parse.

use super::{ANALYZER_KEYS, Leaf, Mapping, MappingError, NAME_PREFIX, Value};

impl Leaf {
    /// A pin's module reads and searches a field alike: a `search_analyzer`
    /// or `search_quote_analyzer` that differs from a pin, in either direction,
    /// is not served. Built-in and index-defined analyzers may differ.
    pub(super) fn check_pinned_analyzers(&self, name: &str) -> Result<(), MappingError> {
        let text = |key: &str| self.get(key).and_then(Value::text);
        let index = text("analyzer").unwrap_or("default");
        for key in ["search_analyzer", "search_quote_analyzer"] {
            let search = text(key).unwrap_or(index);
            let same = search == index
                || (matches!(search, "default" | "standard")
                    && matches!(index, "default" | "standard"));
            let pinned = |a: &str| a.starts_with(oss_ext::pin::NAME_PREFIX);
            if (pinned(index) || pinned(search)) && !same {
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                return Err(MappingError::unsupported(&format!(
                    "[{key}] [{search}] differing from the analyzer [{index}] on field [{name}]"
                )));
            }
        }
        Ok(())
    }
}

impl Mapping {
    /// A caller whose index defines no analyzers refuses a name that is not
    /// `standard`, a built-in or a pin, as it refused every such name before.
    pub(super) fn check_no_custom_analyzers(&self) -> Result<(), MappingError> {
        for (name, leaf) in self.leaves() {
            for key in ANALYZER_KEYS {
                let a = leaf.get(key).and_then(Value::text);
                if let Some(a) = a.filter(|a| self.custom_analyzer_names_contain(a)) {
                    // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                    return Err(MappingError::unsupported(&format!(
                        "analyzer [{a}] on field [{name}]"
                    )));
                }
            }
        }
        Ok(())
    }

    fn custom_analyzer_names_contain(&self, a: &str) -> bool {
        !matches!(a, "default" | "standard")
            && !a.starts_with(NAME_PREFIX)
            && !crate::lucene::builtin::is_builtin(a)
    }

    /// The analyzer names the mapping's fields use that the index must
    /// define in `index.analysis`: not `default`, `standard`, a built-in or a
    /// pin. Sorted, once each.
    pub fn custom_analyzer_names(&self) -> Vec<String> {
        // ALLOC: one name a distinct analyzer, at most one a field.
        let mut names: Vec<String> = Vec::new();
        for (_, leaf) in self.leaves() {
            for key in ANALYZER_KEYS {
                let a = leaf.get(key).and_then(Value::text);
                if let Some(a) = a.filter(|a| {
                    !matches!(*a, "default" | "standard")
                        && !a.starts_with(NAME_PREFIX)
                        && !crate::lucene::builtin::is_builtin(a)
                }) {
                    // ALLOC: as above.
                    names.push(a.to_owned());
                }
            }
        }
        names.sort();
        names.dedup();
        names
    }
}
