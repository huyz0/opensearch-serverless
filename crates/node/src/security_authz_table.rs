//! The authorization rules by pattern, built once from the tables in
//! [`super`], so a request finds its rule by a hash of its pattern and not
//! by a scan of every row.

use oss_rest::Method;

use super::{ALL_ACCESS, HANDLER, RULES, Rule, doc_reads, knn, maintenance};

/// What a pattern resolves to; built once, so a request finds its rule by a
/// hash of its pattern and not by a scan of every row.
pub(super) enum Entry {
    Handler,
    AllAccess,
    /// The rows for the pattern, in table order: the first whose methods
    /// hold the request's method wins.
    Rows(Vec<(&'static [Method], Rule)>),
}

pub(super) fn table() -> &'static std::collections::HashMap<&'static str, Entry> {
    static TABLE: std::sync::OnceLock<std::collections::HashMap<&'static str, Entry>> =
        std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        // ALLOC: once per process, one entry a pattern of the tables.
        let mut map = std::collections::HashMap::new();
        for (methods, pattern, rule) in RULES
            .iter()
            .chain(doc_reads::RULES.iter())
            .chain(knn::RULES.iter())
            .chain(maintenance::RULES.iter())
        {
            if let Entry::Rows(rows) = map
                .entry(*pattern)
                .or_insert_with(|| Entry::Rows(Vec::new()))
            {
                // ALLOC: as above.
                rows.push((*methods, *rule));
            }
        }
        // The handler and all-access lists decide before any row.
        for pattern in HANDLER {
            map.insert(*pattern, Entry::Handler);
        }
        for pattern in ALL_ACCESS {
            map.entry(*pattern)
                .and_modify(|e| {
                    if !matches!(e, Entry::Handler) {
                        *e = Entry::AllAccess;
                    }
                })
                .or_insert(Entry::AllAccess);
        }
        map
    })
}
