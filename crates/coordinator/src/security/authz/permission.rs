//! One stored index permission, read into what the node enforces of it.

use oss_doc::mapping::json::Json;

use super::{IndexPermission, strings};

/// The permission in `p` (one element of a role's `index_permissions`).
pub(super) fn index_permission(p: &Json) -> IndexPermission {
    let present = |k: &str| match p.get(k) {
        Some(Json::Str(s)) => !s.is_empty(),
        Some(Json::Arr(a)) => !a.is_empty(),
        Some(Json::Null) | None => false,
        Some(_) => true,
    };
    let dls = match p.get("dls") {
        Some(Json::Str(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    let fls = strings(p, "fls");
    // Only an array of non-empty entries is a field list: `~field` hides a
    // field, any other entry shows only it (`*` and `?` allowed in both).
    // Anything else (a string, an empty entry, a bare `~`) grants nothing.
    let fls_list = matches!(p.get("fls"), Some(Json::Arr(a)) if a.len() == fls.len())
        && fls.iter().all(|f| !f.is_empty() && f != "~");
    // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
    let mut include: Vec<String> = Vec::new();
    // ALLOC: as above.
    let mut hidden: Vec<String> = Vec::new();
    if fls_list {
        for f in &fls {
            match f.strip_prefix('~') {
                // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
                Some(name) => hidden.push(name.to_owned()),
                None => include.push(f.clone()),
            }
        }
    }
    include.sort();
    include.dedup();
    hidden.sort();
    hidden.dedup();
    let masked_list = strings(p, "masked_fields");
    // Only an array of entries the reader can apply is a mask list: a name
    // (wildcards allowed), `name::ALGORITHM` of a supported algorithm, or
    // `name::/regex/::replacement` with a regex that compiles within the limits.
    // Any other entry makes the permission grant nothing.
    let plain_mask = matches!(p.get("masked_fields"), Some(Json::Arr(a)) if a.len() == masked_list.len())
        && masked_list.len() <= oss_types::mask::MAX_ENTRIES
        && masked_list.iter().all(|f| mask_entry_ok(f));
    let field_rules = (present("fls") && !fls_list)
        || (present("masked_fields") && !plain_mask)
        || (dls.is_none() && present("dls"));
    // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
    let mut masked = if plain_mask { masked_list } else { Vec::new() };
    masked.sort();
    masked.dedup();
    IndexPermission {
        patterns: strings(p, "index_patterns"),
        actions: strings(p, "allowed_actions"),
        restricted: field_rules
            || dls.is_some()
            || !include.is_empty()
            || !hidden.is_empty()
            || !masked.is_empty(),
        dls,
        field_rules,
        include,
        hidden,
        masked,
    }
}

/// Whether the reader can apply `entry`: it parses, and a regex compiles
/// within the size limit the reader compiles it under.
fn mask_entry_ok(entry: &str) -> bool {
    use oss_types::mask::{Action, REGEX_SIZE_LIMIT, parse};
    match parse(entry).map(|e| e.action) {
        None => false,
        Some(Action::Digest(_)) => true,
        Some(Action::Regex { pattern, .. }) => regex::RegexBuilder::new(pattern)
            .size_limit(REGEX_SIZE_LIMIT)
            .build()
            .is_ok(),
    }
}
