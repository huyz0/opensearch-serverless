//! Which requests name indices a route node may send to Java: a read whose
//! path's first segment is a list of concrete names.
//!
//! Never a candidate: a path whose first segment starts with `_` (a root
//! route), a name starting with `.` (system, hidden or tenant-mapped), an
//! endpoint whose body may name other indices (`_msearch`, `_mget`) or
//! that is this cluster's own (`_serverless`), a
//! pattern (`*`, `?`), date math (`<...>`), an exclusion
//! (`-name`), a remote cluster (`cluster:name`), an empty name, a segment
//! that does not percent-decode, and every write.
//!
//! A write to one concrete name is [`written`]: it goes to Java only when
//! Java holds the name, so an auto-create makes an unlisted index rather
//! than a stock one (ADR 0218 section 9).

use std::borrow::Cow;
use std::fmt::Write as _;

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

/// Endpoints never sent elsewhere, whatever the method: those whose body
/// may name other indices than the path, and this cluster's own
/// (`_serverless`, a release of a name Java holds among them).
const NEVER_SENT: &[&str] = &["_msearch", "_mget", "_mtermvectors", "_serverless"];

/// The names a read's path names, in order, or `None` when the request is
/// not one a route node may send elsewhere.
pub(crate) fn named(method: Method, path: &str) -> Option<Vec<Cow<'_, str>>> {
    let rest = path.strip_prefix('/')?;
    let (first, after) = rest.split_once('/').unwrap_or((rest, ""));
    let mut parts = after.split('/');
    let endpoint = parts.next().unwrap_or("");
    let more = parts.next().is_some_and(|p| !p.is_empty());
    let read = !NEVER_SENT.contains(&endpoint)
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

/// The writes a route node may send to the index's home, by method and
/// the endpoints after the name: whether an id follows, and whether it
/// must.
const WRITES: &[(Method, &str, Id)] = &[
    (Method::Put, "_doc", Id::Must),
    (Method::Post, "_doc", Id::May),
    (Method::Delete, "_doc", Id::Must),
    (Method::Put, "_create", Id::Must),
    (Method::Post, "_create", Id::Must),
    (Method::Post, "_update", Id::Must),
    (Method::Put, "_bulk", Id::Never),
    (Method::Post, "_bulk", Id::Never),
];

/// Whether a write endpoint takes an id after it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Id {
    Must,
    May,
    Never,
}

/// The one name a document write's path names (index, create, update,
/// delete of a document, or a bulk on a path index), or `None` for any
/// other request or a name that is not concrete.
pub(crate) fn written(method: Method, path: &str) -> Option<Cow<'_, str>> {
    let rest = path.strip_prefix('/')?;
    let mut parts = rest.split('/');
    let first = parts.next()?;
    let endpoint = parts.next()?;
    let id = parts.next().filter(|p| !p.is_empty());
    if parts.next().is_some() {
        return None;
    }
    let (_, _, takes) = WRITES
        .iter()
        .find(|(m, e, _)| *m == method && *e == endpoint)?;
    let fits = match takes {
        Id::Must => id.is_some(),
        Id::May => true,
        Id::Never => id.is_none(),
    };
    if !fits || first.starts_with('_') {
        return None;
    }
    let name = decode_component(first, false).ok()?;
    (concrete(&name) && !name.contains(',')).then_some(name)
}

/// The parts of a comma list.
/// Appends `name` to `url` as one path segment, escaping every byte but
/// those an index name keeps as written.
pub(crate) fn push_name(url: &mut String, name: &str) {
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+') {
            url.push(char::from(b));
        } else {
            let _ = write!(url, "%{b:02X}");
        }
    }
}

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
