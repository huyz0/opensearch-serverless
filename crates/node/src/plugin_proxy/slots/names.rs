//! The names a request's path names, as the slot divert places them: the
//! path's first segment, when it is a list of concrete names.
//!
//! Not placed (the request stays here): a path whose first segment starts
//! with `_` (a root route), a pattern (`*`, `?`), `_all`, date math
//! (`<...>`), an exclusion (`-name`), a remote cluster (`cluster:name`), an
//! empty name, more than [`MAX_NAMES`] names, and a segment that does not
//! percent-decode. A name every cluster keeps for itself
//! ([`crate::settings::clusters_live::is_local`]) is dropped from the list.

use oss_rest::decode_component;

/// The most names a path is placed by.
pub(super) const MAX_NAMES: usize = 64;

/// The names `path` names, decoded, or `None` when it names none to place.
pub(super) fn named(path: &str) -> Option<Vec<String>> {
    let rest = path.strip_prefix('/')?;
    let first = rest.split_once('/').map_or(rest, |(first, _)| first);
    if first.is_empty() || first.starts_with('_') {
        return None;
    }
    let decoded = decode_component(first, false).ok()?;
    // ALLOC: one name a comma-separated part, at most MAX_NAMES.
    let mut names = Vec::new();
    for name in decoded.split(',') {
        if !concrete(name) || names.len() == MAX_NAMES {
            return None;
        }
        if !crate::settings::clusters_live::is_local(name) {
            // ALLOC: one name, bounded by the request line.
            names.push(name.to_owned());
        }
    }
    (!names.is_empty()).then_some(names)
}

/// Whether `name` names one index or alias.
fn concrete(name: &str) -> bool {
    !name.is_empty()
        && name != "_all"
        && !name.starts_with(['-', '_', '<'])
        && !name.contains(['*', '?', ':'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_names_its_first_segments_concrete_names() {
        assert_eq!(named("/acme_x/_search"), Some(vec!["acme_x".to_owned()]));
        assert_eq!(
            named("/a%2Cb/_doc/1"),
            Some(vec!["a".to_owned(), "b".to_owned()])
        );
        assert_eq!(named("/acme_x"), Some(vec!["acme_x".to_owned()]));
        assert_eq!(
            named("/.plugins-x,acme_x/_search"),
            Some(vec!["acme_x".to_owned()])
        );
        for none in [
            "/_bulk",
            "/_cat/indices/acme_x",
            "/",
            "",
            "/a*/_search",
            "/_all/_search",
            "/-a/_search",
            "/c:a/_search",
            "/%3Cd%7Bnow%7D%3E/_search",
            "/a,,b/_search",
            "/.plugins-x/_search",
            "/%ZZ/_search",
        ] {
            assert_eq!(named(none), None, "{none}");
        }
        let many = (0..=MAX_NAMES)
            .map(|i| format!("n{i}"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(named(&format!("/{many}/_search")), None);
    }
}
