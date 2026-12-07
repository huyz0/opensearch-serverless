//! Users that are looked up by name rather than held in the snapshot
//! ([ADR 0190](../../../../docs/adr/0190-sharded-security-directory-sets.md)).

use std::sync::Arc;

use oss_doc::mapping::json::{Json, parse};

use super::config::User;

/// Why a user could not be looked up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupError {
    /// The node's budget for store reads is spent.
    Throttled,
    /// The store could not be read.
    Unavailable,
}

/// What a lookup found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// The stored user.
    Found(User),
    /// No such user.
    Absent,
    /// Not looked up: see [`LookupError`].
    Failed(LookupError),
}

/// Where a moved set's users are read from.
pub trait UserSource: Send + Sync {
    /// The stored user `name`.
    fn lookup(&self, name: &str) -> Lookup;
}

/// A shared [`UserSource`], or none. Every handle compares equal, so a
/// [`super::Config`] still compares by what it holds.
#[derive(Clone, Default)]
pub struct Source(Option<Arc<dyn UserSource>>);

impl Source {
    /// A handle on `source`.
    pub fn new(source: Arc<dyn UserSource>) -> Self {
        Self(Some(source))
    }

    pub(super) fn lookup(&self, name: &str) -> Lookup {
        self.0.as_ref().map_or(Lookup::Absent, |s| s.lookup(name))
    }
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Source(set)"
        } else {
            "Source(none)"
        })
    }
}

impl PartialEq for Source {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Source {}

fn strings(doc: &Json, key: &str) -> Vec<String> {
    match doc.get(key) {
        Some(Json::Arr(items)) => items
            .iter()
            .filter_map(|i| match i {
                Json::Str(s) => Some(s.clone()),
                _ => None,
            })
            // ALLOC: one request's user, bounded by its stored document.
            .collect(),
        // ALLOC: none.
        _ => Vec::new(),
    }
}

impl User {
    /// The user a stored document describes.
    pub fn from_doc(doc: &Json) -> Self {
        Self {
            hash: match doc.get("hash") {
                Some(Json::Str(h)) => h.clone(),
                // ALLOC: none.
                _ => String::new(),
            },
            backend_roles: strings(doc, "backend_roles"),
            roles: strings(doc, "opendistro_security_roles"),
            attributes: match doc.get("attributes") {
                // ALLOC: one name each, bounded by the stored document.
                Some(Json::Obj(members)) => members.iter().map(|(k, _)| k.clone()).collect(),
                // ALLOC: none.
                _ => Vec::new(),
            },
            values: match doc.get("attributes") {
                // ALLOC: one pair each, bounded by the stored document.
                Some(Json::Obj(members)) => members
                    .iter()
                    .filter_map(|(k, v)| match v {
                        // ALLOC: one pair each, bounded by the stored document.
                        Json::Str(s) => Some((k.clone(), s.clone())),
                        _ => None,
                    })
                    // ALLOC: the collected pairs, bounded by the stored document.
                    .collect(),
                // ALLOC: none.
                _ => Vec::new(),
            },
        }
    }

    /// The user stored as `bytes`, if they are JSON.
    pub fn from_stored(bytes: &[u8]) -> Option<Self> {
        parse(bytes).ok().map(|doc| Self::from_doc(&doc))
    }
}
