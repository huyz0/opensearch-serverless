//! Which requests name indices a route node may send to Java: a read whose
//! path's first segment is a list of concrete names.
//!
//! Never a candidate: a path whose first segment starts with `_` (a root
//! route), a name starting with `.` (system, hidden or tenant-mapped), an
//! endpoint whose body may name other indices (`_msearch`, `_mget`), a
//! pattern (`*`, `?`), date math (`<...>`), an exclusion
//! (`-name`), a remote cluster (`cluster:name`), an empty name, a segment
//! that does not percent-decode, and every write. A write to a name this
//! node does not hold is served here, so an auto-create makes an unlisted
//! index rather than a stock one (ADR 0218 section 9).

use std::borrow::Cow;

use oss_rest::{Method, decode_component};

/// The endpoints after an index a `POST` may name and still be a read, with
/// whether one more segment (an id, `query`) may follow.
const POST_READS: &[(&str, bool)] = &[
    ("_search", false),
    ("_count", false),
    ("_field_caps", false),
    ("_validate", true),
    ("_explain", true),
    ("_search_shards", false),
    ("_termvectors", true),
    ("_rank_eval", false),
];

/// Endpoints whose body may name other indices than the path: never sent
/// elsewhere, whatever the method.
const BODY_NAMES: &[&str] = &["_msearch", "_mget", "_mtermvectors"];

/// The names a read's path names, in order, or `None` when the request is
/// not one a route node may send elsewhere.
pub(crate) fn named(method: Method, path: &str) -> Option<Vec<Cow<'_, str>>> {
    let rest = path.strip_prefix('/')?;
    let (first, after) = rest.split_once('/').unwrap_or((rest, ""));
    let mut parts = after.split('/');
    let endpoint = parts.next().unwrap_or("");
    let more = parts.next().is_some_and(|p| !p.is_empty());
    let read = !BODY_NAMES.contains(&endpoint)
        && match method {
            Method::Get | Method::Head => true,
            Method::Post => {
                POST_READS
                    .iter()
                    .any(|(e, one_more)| *e == endpoint && (!more || *one_more))
                    && parts.next().is_none()
            }
            _ => false,
        };
    if !read || first.is_empty() || first.starts_with('_') {
        return None;
    }
    let decoded = decode_component(first, false).ok()?;
    if decoded.starts_with('_') {
        return None;
    }
    let mut names = Vec::new();
    for name in split(&decoded) {
        if !concrete(name) {
            return None;
        }
        // ALLOC: one name a comma-separated part of the request line, which
        // the initial line limit bounds.
        names.push(Cow::Owned(name.to_owned()));
    }
    Some(names)
}

/// The parts of a comma list.
fn split(list: &str) -> impl Iterator<Item = &str> {
    list.split(',')
}

/// Whether `name` names one index or alias, not an expression.
fn concrete(name: &str) -> bool {
    !name.is_empty()
        // A dot name is a system or hidden index, or a Dashboards name a
        // tenant's namespace maps: always this cluster's.
        && !name.starts_with(['-', '<', '_', '.'])
        && !name.contains(['*', '?', ':', '<', '>'])
}

#[cfg(test)]
#[path = "names_tests.rs"]
mod tests;
