//! How a route path splits into segments.

use super::{Route, Segment};

/// The segments of `path` as ranges, split as Java's `String#split("/")`
/// splits after `PathTrie` skips the leading empty one.
pub(crate) fn split(path: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let trimmed = path.trim_end_matches('/');
    let (start, body) = match trimmed.strip_prefix('/') {
        Some(rest) => (1usize, rest),
        None => (0, trimmed),
    };
    let mut pos = start;
    let mut done = body.is_empty();
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let rest = &path[pos..start.saturating_add(body.len())];
        let len = rest.find('/').unwrap_or_else(|| {
            done = true;
            rest.len()
        });
        let r = pos..pos.saturating_add(len);
        pos = r.end.saturating_add(1);
        Some(r)
    })
}

/// Whether `path` is the prefix route's path or under it, on whole segments.
pub(super) fn under(route: &Route, path: &str) -> bool {
    let mut segs = split(path);
    route.segments.iter().all(|seg| match (seg, segs.next()) {
        (Segment::Literal(lit), Some(r)) => path[r] == **lit,
        _ => false,
    })
}
