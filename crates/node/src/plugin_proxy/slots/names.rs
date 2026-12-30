//! The names a request's path names, as the slot divert places them: the
//! path's first segment, when it is a list of concrete names, or for a root
//! route in [`ROOT`] the segment that names indices or aliases.
//!
//! Not placed (the request stays here): any other path whose first segment
//! starts with `_`, a pattern (`*`, `?`), `_all`, date math
//! (`<...>`), an exclusion (`-name`), a remote cluster (`cluster:name`), an
//! empty name, more than [`MAX_NAMES`] names, and a segment that does not
//! percent-decode. A name every cluster keeps for itself
//! ([`crate::settings::clusters_live::is_local`]) is dropped from the list.

use oss_rest::decode_component;

/// The most names a path is placed by.
pub(super) const MAX_NAMES: usize = 64;

/// The root routes whose path names indices or aliases past its first
/// segment: the parameter `{index}`, `{indices}` or `{name}` is the list.
const ROOT: &[&str] = &[
    "/_alias/{name}",
    "/_aliases/{name}",
    "/_cat/aliases/{name}",
    "/_cat/count/{index}",
    "/_cat/indices/{index}",
    "/_cat/recovery/{index}",
    "/_cat/segments/{index}",
    "/_cat/shards/{index}",
    "/_cluster/health/{index}",
    "/_cluster/state/{metric}/{indices}",
    "/_data_stream/{name}",
    "/_data_stream/{name}/_stats",
    "/_list/indices/{index}",
    "/_list/shards/{index}",
    "/_opendistro/_ism/add/{index}",
    "/_opendistro/_ism/change_policy/{index}",
    "/_opendistro/_ism/explain/{index}",
    "/_opendistro/_ism/remove/{index}",
    "/_opendistro/_ism/retry/{index}",
    "/_opendistro/_refresh_search_analyzers/{index}",
    "/_plugins/_ism/add/{index}",
    "/_plugins/_ism/change_policy/{index}",
    "/_plugins/_ism/explain/{index}",
    "/_plugins/_ism/remove/{index}",
    "/_plugins/_ism/retry/{index}",
    "/_plugins/_refresh_search_analyzers/{index}",
    "/_plugins/_knn/clear_cache/{index}",
    "/_plugins/_knn/warmup/{index}",
    "/_plugins/_replication/{index}/_start",
    "/_plugins/_replication/{index}/_status",
    "/_plugins/_replication/{index}/_stop",
    "/_resolve/index/{index}",
    "/_serverless/split/{index}/{unit}",
];

/// The root routes whose `{name}` names something other than an index or
/// alias: a template, a security entity, a model, a snapshot, a setting.
const NOT_NAMES: &[&str] = &[
    "/_cat/templates/{name}",
    "/_component_template/{name}",
    "/_feature/{name}",
    "/_featureset/{name}",
    "/_featureset/{name}/_addfeatures",
    "/_featureset/{name}/_addfeatures/{query}",
    "/_featureset/{name}/_createmodel",
    "/_index_template/_simulate/{name}",
    "/_index_template/_simulate_index/{name}",
    "/_index_template/{name}",
    "/_model/{name}",
    "/_plugins/_security/api/actiongroup/{name}",
    "/_plugins/_security/api/actiongroups/{name}",
    "/_plugins/_security/api/internalusers/{name}",
    "/_plugins/_security/api/roles/{name}",
    "/_plugins/_security/api/rolesmapping/{name}",
    "/_plugins/_security/api/tenants/{name}",
    "/_plugins/_security/api/user/{name}",
    "/_plugins/geospatial/ip2geo/datasource/{name}",
    "/_plugins/geospatial/ip2geo/datasource/{name}/_settings",
    "/_serverless/migrations/{id}/_signal/{name}",
    "/_settings/{name}",
    "/_snapshot/{repository}/{name}",
    "/_snapshot/{repository}/{snapshot}/{index}/_status",
    "/_snapshot/{repo}/{name}",
    "/_snapshot/{repo}/{name}/_clone/{target}",
    "/_snapshot/{repo}/{name}/_restore",
    "/_template/{name}",
];

/// The prefixes of root routes whose `{name}` is never an index: learning
/// to rank's stores, feature sets, features and models.
const NOT_NAMES_UNDER: &[&str] = &["/_ltr/", "/_plugins/_ltr/", "/_opendistro/_ltr/"];

/// Whether route `pattern` is placed as it should be: a root route with a
/// segment that may name indices (`{index}`, `{indices}`, `{name}`,
/// `{alias}`, `{target}`, `{data_stream}`, `{stream}`) is in [`ROOT`] or
/// [`NOT_NAMES`], or under a prefix of [`NOT_NAMES_UNDER`]; any other
/// route places by its first segment or not at all.
pub(super) fn classified(pattern: &str) -> bool {
    let root_names = pattern.starts_with("/_")
        && pattern.split('/').skip(2).any(|param| {
            names_param(param)
                || matches!(param, "{alias}" | "{target}" | "{data_stream}" | "{stream}")
        });
    !root_names
        || ROOT.contains(&pattern)
        || NOT_NAMES.contains(&pattern)
        || NOT_NAMES_UNDER.iter().any(|p| pattern.starts_with(p))
}

/// Whether `param`, a route's `{...}` segment, names indices or aliases.
fn names_param(param: &str) -> bool {
    matches!(param, "{index}" | "{indices}" | "{name}")
}

/// The segment of `rest` (a path without its leading `/`) that a [`ROOT`]
/// route names indices in.
fn root_segment(rest: &str) -> Option<&str> {
    // The router drops a trailing `/`, so a route matches without it.
    let rest = rest.trim_end_matches('/');
    ROOT.iter().find_map(|route| {
        let mut at = None;
        let mut path = rest.split('/');
        for want in route.trim_start_matches('/').split('/') {
            let got = path.next()?;
            if names_param(want) {
                at = Some(got);
            } else if !want.starts_with('{') && want != got {
                return None;
            }
        }
        path.next().is_none().then_some(at).flatten()
    })
}

/// The names `path` names, decoded, or `None` when it names none to place.
pub(super) fn named(path: &str) -> Option<Vec<String>> {
    let rest = path.strip_prefix('/')?;
    let first = rest.split_once('/').map_or(rest, |(first, _)| first);
    let first = if first.starts_with('_') {
        root_segment(rest)?
    } else {
        first
    };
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
        assert_eq!(
            named("/_cat/indices/acme_x"),
            Some(vec!["acme_x".to_owned()])
        );
        assert_eq!(
            named("/_cat/indices/acme_x/"),
            Some(vec!["acme_x".to_owned()])
        );
        assert_eq!(
            named("/_plugins/_ism/add/acme_x//"),
            Some(vec!["acme_x".to_owned()])
        );
        assert_eq!(
            named("/_cluster/state/metadata/acme_x,acme_y"),
            Some(vec!["acme_x".to_owned(), "acme_y".to_owned()])
        );
        assert_eq!(
            named("/_serverless/split/acme_x/3"),
            Some(vec!["acme_x".to_owned()])
        );
        assert_eq!(
            named("/_plugins/_replication/acme_x/_start"),
            Some(vec!["acme_x".to_owned()])
        );
        for none in [
            "/_bulk",
            "/_cat/indices",
            "/_cat/indices/acme_x/more",
            "/_data_stream/_stats",
            "/_template/acme_x",
            "/_plugins/_ltr/_model/acme_x",
            "/_plugins/_replication/acme_x/_other",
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
