//! The roles a user holds, one of them possibly carried inline, and whether
//! one user's grants cover a role.

use std::collections::BTreeSet;

use oss_doc::mapping::json::Json;

use super::{Authz, Role, role_of};

impl Role {
    /// The role a role document describes.
    #[must_use]
    pub fn from_doc(doc: &Json) -> Self {
        role_of(doc)
    }
}

/// The roles a user holds: those named, and one carried inline (an API
/// token's own permission list).
#[derive(Debug, Clone, Copy)]
pub struct Held<'a> {
    names: &'a [String],
    inline: Option<&'a Role>,
}

impl<'a> Held<'a> {
    /// The roles `names` and the `inline` one.
    #[must_use]
    pub fn new(names: &'a [String], inline: Option<&'a Role>) -> Self {
        Self { names, inline }
    }

    /// The roles of `authz` that `names` name, then the inline one.
    pub(super) fn iter<'b>(&'b self, authz: &'b Authz) -> impl Iterator<Item = &'b Role> + 'b {
        self.names
            .iter()
            .filter_map(move |r| authz.roles.get(r))
            .chain(self.inline)
    }
}

impl Authz {
    /// `entries` with every action group replaced by its members, to any depth.
    #[must_use]
    pub fn expand(&self, entries: &[String]) -> Vec<String> {
        // ALLOC: one role's entries, at most the groups' members.
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        let mut todo: Vec<&String> = entries.iter().collect();
        while let Some(entry) = todo.pop() {
            match self.groups.get(entry) {
                Some(members) => {
                    if seen.insert(entry.as_str()) {
                        todo.extend(members);
                    }
                }
                None => out.push(entry.clone()),
            }
        }
        out
    }
}

impl<'a> From<&'a Vec<String>> for Held<'a> {
    fn from(names: &'a Vec<String>) -> Self {
        Self::new(names, None)
    }
}

impl<'a> From<&'a [String]> for Held<'a> {
    fn from(names: &'a [String]) -> Self {
        Self::new(names, None)
    }
}
