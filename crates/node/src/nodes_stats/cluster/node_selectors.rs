//! Resolves ordered cluster stats selectors against the held node leases.

use oss_format::NodeLease;

use super::super::host_of;

const COORDINATING_ONLY: &str = "coordinating_only";

pub(super) struct NodeSelectors<'a>(Vec<Selector<'a>>);

struct Selector<'a> {
    raw: &'a str,
    exact_id: bool,
    role: Option<(&'a str, bool)>,
}

impl<'a> NodeSelectors<'a> {
    pub(super) fn new(raw: Option<&'a str>) -> Self {
        // ALLOC: one admitted selector per name in the bounded URL.
        Self(
            raw.unwrap_or_default()
                .split(',')
                .filter(|name| !name.is_empty())
                .map(|raw| Selector {
                    raw,
                    exact_id: false,
                    role: None,
                })
                .collect(),
        )
    }

    pub(super) fn is_default(&self) -> bool {
        self.0.is_empty() || self.0.iter().all(|s| matches!(s.raw, "_all" | "*"))
    }

    pub(super) fn prepare<'b>(
        &mut self,
        leases: impl Iterator<Item = &'b NodeLease> + Clone,
    ) -> Result<(), &'a str> {
        for selector in &mut self.0 {
            if matches!(selector.raw, "_local" | "_master" | "_cluster_manager") {
                continue;
            }
            selector.exact_id = leases.clone().any(|lease| lease.node_id == selector.raw);
            if selector.exact_id {
                continue;
            }
            let Some((key, value)) = selector.raw.split_once(':') else {
                continue;
            };
            if builtin_filter(key) || leases.clone().any(|lease| matches_role(lease, key)) {
                selector.role = Some((
                    key,
                    match value {
                        "false" => false,
                        "true" => true,
                        v if v.trim().is_empty() => true,
                        value => return Err(value),
                    },
                ));
            }
        }
        Ok(())
    }

    pub(super) fn contains(&self, lease: &NodeLease, local: &str) -> bool {
        if self.0.is_empty() {
            return true;
        }
        let name = lease.display_name();
        let host = host_of(&lease.address);
        let mut selected = false;
        for selector in &self.0 {
            match selector.raw {
                "_local" => selected |= lease.node_id == local,
                "_cluster_manager" | "_master" => {}
                exact if selector.exact_id => selected |= lease.node_id == exact,
                pattern => {
                    selected |= pattern == "_all"
                        || simple_match(pattern, name)
                        || simple_match(pattern, host);
                    if let Some((key, enabled)) = selector.role
                        && matches_role(lease, key)
                    {
                        selected = enabled;
                    }
                    if let Some((attribute, pattern)) = selector.raw.split_once(':')
                        && !builtin_filter(attribute)
                        && simple_match(attribute, "zone")
                        && lease.zone().is_some_and(|zone| simple_match(pattern, zone))
                    {
                        selected = true;
                    }
                }
            }
        }
        selected
    }
}

fn builtin_filter(name: &str) -> bool {
    matches!(
        name,
        "data" | "master" | "cluster_manager" | "ingest" | COORDINATING_ONLY
    )
}

pub(super) fn worker_has_role(lease: &NodeLease, key: &str) -> bool {
    let roles = lease.roles();
    match key {
        "master" | "cluster_manager" => roles
            .iter()
            .any(|role| matches!(role.as_str(), "master" | "cluster_manager")),
        COORDINATING_ONLY => roles
            .iter()
            .all(|role| role == oss_cluster::lease::heartbeat::HEARTBEAT_ROLE),
        key if key == oss_cluster::lease::heartbeat::HEARTBEAT_ROLE => false,
        key => roles.iter().any(|role| role == key),
    }
}

fn matches_role(lease: &NodeLease, key: &str) -> bool {
    let can_contain_data = || {
        lease
            .roles()
            .iter()
            .any(|role| matches!(role.as_str(), "data" | "search" | "warm"))
    };
    match key {
        "data" => can_contain_data(),
        COORDINATING_ONLY => {
            !can_contain_data()
                && !worker_has_role(lease, "cluster_manager")
                && !worker_has_role(lease, "ingest")
        }
        // The stock resolver skips the remaining built-in roles. A key
        // with one of those names can still match a published attribute.
        "warm" | "remote_cluster_client" => false,
        key => worker_has_role(lease, key),
    }
}

fn simple_match(pattern: &str, text: &str) -> bool {
    let Some((first, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let Some(text) = text.strip_prefix(first) else {
        return false;
    };
    let Some((middle, last)) = rest.rsplit_once('*') else {
        return text.ends_with(rest);
    };
    let Some(mut remaining) = text.strip_suffix(last) else {
        return false;
    };
    for literal in middle.split('*').filter(|literal| !literal.is_empty()) {
        let Some((_, after)) = remaining.split_once(literal) else {
            return false;
        };
        remaining = after;
    }
    true
}
