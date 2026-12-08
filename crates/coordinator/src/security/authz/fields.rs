//! The field view of a read: what several permissions show together.

use super::IndexPermission;

/// The field view of one read from its granting permissions: a field is
/// shown if any of them shows it. `None` when that cannot be said as one
/// include list or one hidden list (the read is then not granted).
///
/// - one permission: its own include and hidden lists;
/// - any permission showing every field: nothing hidden;
/// - only include lists, none hiding: the union of the includes;
/// - only hiding lists: what every one of them hides. Equal lists give that
///   list; unequal ones are intersected only when every entry is a plain
///   name, since two different patterns cannot be intersected exactly.
pub(super) fn union(granting: &[&IndexPermission]) -> Option<(Vec<String>, Vec<String>)> {
    let first = granting.first()?;
    if granting.len() == 1 {
        return Some((first.include.clone(), first.hidden.clone()));
    }
    if granting
        .iter()
        .any(|p| p.include.is_empty() && p.hidden.is_empty())
    {
        // ALLOC: one request's patterns, at most the roles' permissions' entries.
        return Some((Vec::new(), Vec::new()));
    }
    if granting.iter().all(|p| p.hidden.is_empty()) {
        // ALLOC: one request's patterns, at most the roles' permissions.
        let mut all: Vec<String> = granting.iter().flat_map(|p| p.include.clone()).collect();
        all.sort();
        all.dedup();
        // ALLOC: one request's patterns, at most the roles' permissions' entries.
        return Some((all, Vec::new()));
    }
    if granting.iter().all(|p| p.include.is_empty()) {
        if granting.iter().all(|p| p.hidden == first.hidden) {
            // ALLOC: one request's patterns, at most the roles' permissions' entries.
            return Some((Vec::new(), first.hidden.clone()));
        }
        let plain = |p: &&IndexPermission| p.hidden.iter().all(|h| !h.contains(['*', '?']));
        if !granting.iter().all(plain) {
            return None;
        }
        // ALLOC: one request's names, at most the roles' hidden entries.
        let mut out: Vec<String> = granting
            .iter()
            .flat_map(|p| p.hidden.iter())
            .filter(|name| {
                granting
                    .iter()
                    .all(|p| p.hidden.iter().any(|h| oss_types::fields::covers(h, name)))
            })
            .cloned()
            // ALLOC: one request's patterns, at most the roles' permissions' entries.
            .collect();
        out.sort();
        out.dedup();
        // ALLOC: one request's patterns, at most the roles' permissions' entries.
        return Some((Vec::new(), out));
    }
    None
}
