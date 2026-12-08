//! What a user may do: the roles' cluster and index permissions, the action
//! groups they name, and the plugin's wildcard rule
//! ([ADR 0051](../../../../docs/adr/0051-authorization-at-the-route-by-action-table.md)).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use oss_doc::mapping::json::{Json, parse};

mod fields;
mod held;
mod permission;
mod tenants;
pub use held::Held;
pub use tenants::TenantPermission;

/// The stock plugin's built-in action groups and roles, as shipped.
const STATIC: &str = include_str!("static_config.json");

/// A permission on indices: the patterns it covers and the actions it grants.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexPermission {
    /// Index patterns (`*` and `?`, and `${user.name}`).
    pub patterns: Vec<String>,
    /// Action names, wildcard patterns or action group names.
    pub actions: Vec<String>,
    /// Whether the permission carries document-level security, field-level
    /// security or masked fields, none of which this node enforces: such a
    /// permission grants nothing, so a role is never looser than the plugin's.
    pub restricted: bool,
    /// The document-level security query, as stored (`${user.name}` and
    /// `${user.roles}` unsubstituted); a permission with one grants only
    /// what a filtered read can carry, see [`Authz::index_filter`].
    pub dls: Option<String>,
    /// Whether the permission carries field-level security or masked
    /// fields, or a `dls` of a shape this node does not read: it grants
    /// nothing at all.
    pub field_rules: bool,
    /// The patterns an `fls` shows only (its entries without `~`), sorted;
    /// empty when it shows every field.
    pub include: Vec<String>,
    /// The patterns an `fls` hides (its `~field` entries), sorted.
    pub hidden: Vec<String>,
    /// The fields `masked_fields` (plain names only) returns as a digest, sorted.
    pub masked: Vec<String>,
}

/// What a read of some indices carries for a user: the query it must also
/// match and the fields it must not return or mention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    /// The document-level security query (a JSON object); none when the
    /// roles grant every document.
    pub query: Option<String>,
    /// The patterns field-level security shows only, sorted; none when it
    /// shows every field. A pattern covers its children.
    pub include: Vec<String>,
    /// The patterns field-level security hides, sorted; none when it hides none.
    pub hidden: Vec<String>,
    /// The fields a read returns as a digest, sorted; none when it masks none.
    pub masked: Vec<String>,
}

/// The filter a read of some indices carries for a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filter {
    /// The roles grant the read with no filter.
    None,
    /// The read must also match this query (a JSON object).
    Query(String),
    /// The read is not granted, or a filter could not be made safely.
    Refused,
}

/// The longest filter a read carries.
pub const MAX_FILTER_BYTES: usize = 64 * 1024;

/// A role's permissions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Role {
    /// Cluster-level actions or groups.
    pub cluster: Vec<String>,
    /// Index-level permissions.
    pub indices: Vec<IndexPermission>,
    /// Tenant permissions: the tenant patterns and the actions granted.
    pub tenants: Vec<TenantPermission>,
}

/// The roles and action groups of one snapshot, built-ins included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authz {
    roles: BTreeMap<String, Role>,
    groups: BTreeMap<String, Vec<String>>,
}

fn strings(doc: &Json, key: &str) -> Vec<String> {
    match doc.get(key) {
        Some(Json::Arr(items)) => items
            .iter()
            .filter_map(|i| match i {
                Json::Str(s) => Some(s.clone()),
                _ => None,
            })
            // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
            .collect(),
        // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
        _ => Vec::new(),
    }
}

fn role_of(doc: &Json) -> Role {
    let indices = match doc.get("index_permissions") {
        Some(Json::Arr(items)) => items
            .iter()
            .map(permission::index_permission)
            // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
            .collect(),
        // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
        _ => Vec::new(),
    };
    let tenants = tenants::permissions(doc);
    Role {
        cluster: strings(doc, "cluster_permissions"),
        indices,
        tenants,
    }
}

/// The shipped roles and action groups.
type Shipped = (BTreeMap<String, Role>, BTreeMap<String, Vec<String>>);

fn built_in() -> &'static Shipped {
    static BUILT_IN: OnceLock<Shipped> = OnceLock::new();
    BUILT_IN.get_or_init(|| {
        let doc = parse(STATIC.as_bytes()).unwrap_or(Json::Null);
        // ALLOC: built once per process, from the static configuration.
        let mut roles = BTreeMap::new();
        if let Some(Json::Obj(members)) = doc.get("roles") {
            for (name, role) in members {
                roles.insert(name.clone(), role_of(role));
            }
        }
        // The reserved roles of the plugin's default configuration.
        if let Some(Json::Obj(members)) = parse(super::BUILTIN_DATA.as_bytes())
            .ok()
            .and_then(|d| d.get("roles").cloned())
        {
            for (name, entry) in &members {
                if let Some(doc) = entry.get("doc") {
                    roles.entry(name.clone()).or_insert_with(|| role_of(doc));
                }
            }
        }
        // ALLOC: built once per process, from the static configuration.
        let mut groups = BTreeMap::new();
        if let Some(Json::Obj(members)) = doc.get("action_groups") {
            for (name, actions) in members {
                let list = match actions {
                    Json::Arr(items) => items
                        .iter()
                        .filter_map(|i| match i {
                            Json::Str(s) => Some(s.clone()),
                            _ => None,
                        })
                        // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
                        .collect(),
                    // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
                    _ => Vec::new(),
                };
                groups.insert(name.clone(), list);
            }
        }
        (roles, groups)
    })
}

/// One element of a request's index expression: a character, a `?` or a `*`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tok {
    Lit(char),
    One,
    Many,
}

/// Whether `pattern` (`*` any run, `?` one character) matches every string
/// the request expression `text` can stand for, a `*` or `?` in `text`
/// being a wildcard of the request, not a character.
// ARITH: indices into the two buffers, each stepped by one and bounded by their lengths.
#[allow(clippy::arithmetic_side_effects)]
fn covers(pattern: &str, text: &str) -> bool {
    let t: Vec<Tok> = text
        .chars()
        .map(|c| match c {
            '*' => Tok::Many,
            '?' => Tok::One,
            c => Tok::Lit(c),
        })
        // ALLOC: one request's index name, at most the path's length.
        .collect();
    let p: Vec<char> = pattern.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, ti));
                pi += 1;
            }
            Some('?') if t[ti] != Tok::Many => {
                pi += 1;
                ti += 1;
            }
            Some(c) if t[ti] == Tok::Lit(*c) => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    pi = sp + 1;
                    ti = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    while p.get(pi) == Some(&'*') {
        pi += 1;
    }
    pi == p.len()
}

/// Whether the action name `action` matches `pattern` (`*` and `?`).
// ARITH: indices into the two buffers, each stepped by one and bounded by their lengths.
#[allow(clippy::arithmetic_side_effects)]
fn action_matches(pattern: &str, action: &str) -> bool {
    // ALLOC: two buffers the length of the pattern and the action name, both short.
    let p: Vec<char> = pattern.chars().collect();
    // ALLOC: two buffers the length of the pattern and the action name, both short.
    let t: Vec<char> = action.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, ti));
                pi += 1;
            }
            Some(c) if *c == '?' || *c == t[ti] => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    pi = sp + 1;
                    ti = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    while p.get(pi) == Some(&'*') {
        pi += 1;
    }
    pi == p.len()
}

impl Default for Authz {
    fn default() -> Self {
        Self::new()
    }
}

impl Authz {
    /// The built-ins alone.
    pub fn new() -> Self {
        let (roles, groups) = built_in();
        Self {
            roles: roles.clone(),
            groups: groups.clone(),
        }
    }

    /// Adds a stored role; a built-in of that name is not replaced.
    pub fn add_role(&mut self, name: &str, doc: &Json) {
        if !built_in().0.contains_key(name) {
            // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
            self.roles.insert(name.to_owned(), role_of(doc));
        }
    }

    /// Adds a stored action group; a built-in of that name is not replaced.
    pub fn add_group(&mut self, name: &str, doc: &Json) {
        if !built_in().1.contains_key(name) {
            // ALLOC: a refresh copies each stored document once, at most 1000 a kind.
            self.groups
                .insert(name.to_owned(), strings(doc, "allowed_actions"));
        }
    }

    /// Whether any of `entries` (action names, wildcards or group names,
    /// groups to any depth) grants `action`.
    fn grants(&self, entries: &[String], action: &str) -> bool {
        let mut seen = BTreeSet::new();
        self.grants_in(entries, action, &mut seen)
    }

    fn grants_in<'a>(
        &'a self,
        entries: &'a [String],
        action: &str,
        seen: &mut BTreeSet<&'a str>,
    ) -> bool {
        entries.iter().any(|entry| match self.groups.get(entry) {
            Some(members) => seen.insert(entry) && self.grants_in(members, action, seen),
            None => action_matches(entry, action),
        })
    }

    /// Whether `roles` hold what `all_access` holds: the cluster permission
    /// `*` and an index permission over `*` granting `*`, written as such.
    pub fn all_access<'r>(&self, roles: impl Into<Held<'r>>) -> bool {
        let roles = roles.into();
        let held = || roles.iter(self);
        held().any(|r| r.cluster.iter().any(|c| c == "*"))
            && held().any(|r| {
                r.indices.iter().filter(|p| !p.restricted).any(|p| {
                    p.patterns.iter().any(|x| x == "*") && p.actions.iter().any(|a| a == "*")
                })
            })
    }

    /// Whether any of `roles` grants the cluster-level `action`.
    pub fn cluster_allows<'r>(&self, roles: impl Into<Held<'r>>, action: &str) -> bool {
        let roles = roles.into();
        roles.iter(self).any(|r| self.grants(&r.cluster, action))
    }

    /// Whether any of `roles` grants `action` on every index in `indices`,
    /// each index (a name or an expression with `*`) covered by one
    /// permission's pattern that grants the action. No index is the request
    /// for all of them. `user` replaces `${user.name}` in a pattern, except
    /// that a name holding a wildcard voids the pattern.
    pub fn indices_allow<'r>(
        &self,
        roles: impl Into<Held<'r>>,
        user: &str,
        action: &str,
        indices: &[&str],
    ) -> bool {
        let roles = roles.into();
        let all = ["*"];
        let wanted: &[&str] = if indices.is_empty() { &all } else { indices };
        wanted.iter().all(|index| {
            roles
                .iter(self)
                .flat_map(|r| r.indices.iter())
                .filter(|p| !p.restricted && self.grants(&p.actions, action))
                .flat_map(|p| p.patterns.iter())
                .any(|pattern| covers_for(pattern, user, index))
        })
    }

    /// Whether any of `roles` grants `action` on some index pattern.
    pub fn grants_anywhere<'r>(&self, roles: impl Into<Held<'r>>, action: &str) -> bool {
        let roles = roles.into();
        roles
            .iter(self)
            .flat_map(|r| r.indices.iter())
            .any(|p| !p.field_rules && self.grants(&p.actions, action))
    }

    /// What a read of `indices` carries for `roles`, or `None` when it is not
    /// granted: each index must be covered by a permission granting
    /// `action`; an index with a granting permission that has no `dls` is
    /// unfiltered, otherwise its query is the OR of its granting
    /// permissions' queries, each made by `substitute` (which refuses a
    /// query it cannot make safely). The granting permissions must agree on
    /// the masked fields; their field-level security is the union of what
    /// each shows (the `fields::union` rule), and every index must carry one query,
    /// one field view and one mask list, since the read carries one.
    /// Permissions with an invalid `fls` or masked entry never count.
    pub fn index_scope<'r>(
        &self,
        roles: impl Into<Held<'r>>,
        user: &str,
        action: &str,
        indices: &[&str],
        substitute: &dyn Fn(&str) -> Option<String>,
    ) -> Option<Scope> {
        let roles = roles.into();
        let all = ["*"];
        let wanted: &[&str] = if indices.is_empty() { &all } else { indices };
        // ALLOC: one request's filter, at most MAX_FILTER_BYTES.
        let mut agreed: Option<Agreed> = None;
        // Each distinct query is made once, however many indices name it.
        // ALLOC: one request's queries, at most the roles' permissions.
        let mut made: BTreeMap<&str, Option<String>> = BTreeMap::new();
        for index in wanted {
            let granting: Vec<&IndexPermission> = roles
                .iter(self)
                .flat_map(|r| r.indices.iter())
                .filter(|p| !p.field_rules && self.grants(&p.actions, action))
                .filter(|p| p.patterns.iter().any(|pat| covers_for(pat, user, index)))
                // ALLOC: one request's permissions, at most the roles' permissions.
                .collect();
            let first = granting.first()?;
            if granting.iter().any(|p| p.masked != first.masked) {
                return None;
            }
            let (include, hidden) = fields::union(&granting)?;
            // Roles that show different fields must also show the same documents:
            // the union of fields and of queries would show a document's fields
            // the role that matched it does not.
            if granting
                .iter()
                .any(|p| p.include != first.include || p.hidden != first.hidden)
                && granting.iter().any(|p| p.dls != first.dls)
            {
                return None;
            }
            // ALLOC: one request's queries, at most the roles' permissions.
            let mut queries = BTreeSet::new();
            if granting.iter().all(|p| p.dls.is_some()) {
                for p in &granting {
                    let template = p.dls.as_deref()?;
                    let made = made.entry(template).or_insert_with(|| substitute(template));
                    queries.insert(made.clone()?);
                }
            }
            let here = (queries, include, hidden, first.masked.clone());
            match &agreed {
                None => agreed = Some(here),
                Some(prev) if *prev == here => {}
                Some(_) => return None,
            }
        }
        let (queries, include, hidden, masked) = agreed.unwrap_or_default();
        let query = match queries.len() {
            0 => None,
            1 => queries.into_iter().next(),
            _ => {
                // ALLOC: one request's filter, at most MAX_FILTER_BYTES.
                let list: Vec<String> = queries.into_iter().collect();
                Some(format!(
                    r#"{{"bool":{{"should":[{}],"minimum_should_match":1}}}}"#,
                    list.join(",")
                ))
            }
        };
        if query.as_ref().is_some_and(|q| q.len() > MAX_FILTER_BYTES) {
            return None;
        }
        Some(Scope {
            query,
            include,
            hidden,
            masked,
        })
    }

    /// The query alone ([`Self::index_scope`]): refused when the read would
    /// also hide fields, which a query cannot carry.
    pub fn index_filter<'r>(
        &self,
        roles: impl Into<Held<'r>>,
        user: &str,
        action: &str,
        indices: &[&str],
        substitute: &dyn Fn(&str) -> Option<String>,
    ) -> Filter {
        let roles = roles.into();
        match self.index_scope(roles, user, action, indices, substitute) {
            Some(Scope {
                query,
                include,
                hidden,
                masked,
            }) if include.is_empty() && hidden.is_empty() && masked.is_empty() => {
                query.map_or(Filter::None, Filter::Query)
            }
            _ => Filter::Refused,
        }
    }
}

/// One index's agreed view: queries, include list, hidden list, masked list.
type Agreed = (BTreeSet<String>, Vec<String>, Vec<String>, Vec<String>);

/// Whether `pattern` covers `index` for `user`: `${user.name}` becomes the
/// name, and a name holding a wildcard voids the pattern.
fn covers_for(pattern: &str, user: &str, index: &str) -> bool {
    if pattern.contains("${user.name}") {
        !user.contains(['*', '?']) && covers(&pattern.replace("${user.name}", user), index)
    } else {
        covers(pattern, index)
    }
}
