//! Resolves ordered node selectors against held node leases.

use oss_format::NodeLease;

use oss_rest::RestError;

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

    /// True when the selector would include this node by ID alone.
    pub(super) fn contains_id(&self, id: &str, local: bool) -> bool {
        if self.0.is_empty() {
            return true;
        }
        // A node without a held role record cannot be included when a role
        // restriction might exclude it.
        if self
            .0
            .iter()
            .any(|selector| selector.role.is_some_and(|(_, enabled)| !enabled))
        {
            return false;
        }
        self.0.iter().any(|selector| match selector.raw {
            "_local" => local,
            "_all" => true,
            "_master" | "_cluster_manager" => false,
            pattern if !selector.exact_id => simple_match(pattern, id),
            exact => exact == id,
        })
    }

    pub(super) fn prepare<'b>(
        &mut self,
        leases: impl Iterator<Item = &'b NodeLease> + Clone,
        local: &str,
    ) -> Result<(), RestError> {
        for selector in &mut self.0 {
            if matches!(selector.raw, "_local" | "_master" | "_cluster_manager") {
                continue;
            }
            selector.exact_id =
                selector.raw == local || leases.clone().any(|lease| lease.node_id == selector.raw);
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
                        v if v.chars().all(java_blank) => true,
                        value => {
                            return Err(RestError::illegal_argument(format!(
                                "Failed to parse value [{value}] as only [true] or [false] are allowed."
                            )));
                        }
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

fn worker_has_role(lease: &NodeLease, key: &str) -> bool {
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

pub(super) fn simple_match(pattern: &str, text: &str) -> bool {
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

fn host_of(address: &str) -> &str {
    address
        .rsplit_once(':')
        .map_or(address, |(host, _)| host)
        .trim_matches(['[', ']'])
}

fn java_blank(c: char) -> bool {
    matches!(
        c,
        '\t'..='\r' | '\u{1c}'..='\u{1f}' | ' ' | '\u{1680}'
            | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200a}'
            | '\u{2028}' | '\u{2029}' | '\u{205f}' | '\u{3000}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exact_id_precedes_the_same_display_name() {
        let exact = NodeLease::new("target", "e", "127.0.0.1:9300", i64::MAX);
        let mut other = NodeLease::new("other", "e", "127.0.0.2:9300", i64::MAX);
        other.name = Some("target".to_owned());
        let leases = [&exact, &other];
        let mut selectors = NodeSelectors::new(Some("target"));
        selectors
            .prepare(leases.into_iter(), "local")
            .expect("selection");
        assert!(selectors.contains(&exact, "local"));
        assert!(!selectors.contains(&other, "local"));
    }

    #[test]
    fn data_exclusions_cover_search_and_warm_roles_and_validate_booleans() {
        let mut search = NodeLease::new("search", "e", "127.0.0.1:9300", i64::MAX);
        search.set_roles(["search".to_owned()]);
        let mut warm = NodeLease::new("warm", "e", "127.0.0.2:9300", i64::MAX);
        warm.set_roles(["warm".to_owned()]);
        let ingest = NodeLease::new("ingest", "e", "127.0.0.3:9300", i64::MAX);
        let leases = [&search, &warm, &ingest];
        let mut selectors = NodeSelectors::new(Some("_all,data:false"));
        selectors
            .prepare(leases.into_iter(), "local")
            .expect("selection");
        assert!(!selectors.contains(&search, "local"));
        assert!(!selectors.contains(&warm, "local"));
        assert!(selectors.contains(&ingest, "local"));
        assert!(!selectors.contains_id("local", true));
        let mut malformed = NodeSelectors::new(Some("_all,data:maybe"));
        assert_eq!(
            malformed
                .prepare(leases.into_iter(), "local")
                .expect_err("invalid boolean")
                .status(),
            400
        );
    }

    #[test]
    fn selects_a_lease_by_name_ipv6_host_or_zone() {
        let mut lease = NodeLease::new("peer", "e", "[2001:db8::1]:9300", i64::MAX);
        lease.name = Some("analytics-east-blue".to_owned());
        lease.set_zone(Some("ap-southeast-2a".to_owned()));
        for (pattern, expected) in [
            ("analytics-*east*blue", true),
            ("analytics-*west*blue", false),
            ("analytics-*east*green", false),
            ("other-*east*blue", false),
            ("2001:db8::*", true),
            ("z*:ap-southeast-*", true),
            ("zone:ap-northeast-*", false),
            ("rack:ap-southeast-*", false),
            ("_master,_cluster_manager", false),
            ("_local", false),
        ] {
            let mut selectors = NodeSelectors::new(Some(pattern));
            selectors.prepare([&lease].into_iter(), "self").unwrap();
            assert_eq!(selectors.contains(&lease, "self"), expected, "{pattern}");
        }
    }

    #[test]
    fn role_filters_follow_selector_order_and_stock_boolean_rules() {
        let mut manager = NodeLease::new("manager", "e", "a:9300", i64::MAX);
        manager.set_roles(["cluster_manager".to_owned()]);
        let mut ingest = NodeLease::new("ingest", "e", "b:9300", i64::MAX);
        ingest.set_roles(["ingest".to_owned()]);
        let mut coordinator = NodeLease::new("coordinator", "e", "c:9300", i64::MAX);
        let heartbeat = oss_cluster::lease::heartbeat::HEARTBEAT_ROLE;
        coordinator.set_roles([heartbeat.to_owned()]);
        let leases = [&manager, &ingest, &coordinator];
        for (patterns, selected) in [
            ("master:true", [true, false, false]),
            ("cluster_manager:\u{2003}", [true, false, false]),
            ("ingest:true", [false, true, false]),
            ("coordinating_only:", [false, false, true]),
            ("_all,master:false,_local", [false, true, true]),
            (
                "_local,_all,master:false,coordinating_only:false",
                [false, true, false],
            ),
        ] {
            let mut selectors = NodeSelectors::new(Some(patterns));
            selectors
                .prepare(leases.into_iter(), "coordinator")
                .unwrap();
            for (lease, expected) in leases.into_iter().zip(selected) {
                assert_eq!(
                    selectors.contains(lease, "coordinator"),
                    expected,
                    "{patterns} for {}",
                    lease.node_id
                );
            }
        }
        let selector = format!("{heartbeat}:true");
        let mut hidden = NodeSelectors::new(Some(&selector));
        hidden.prepare(leases.into_iter(), "coordinator").unwrap();
        assert!(!hidden.contains(&coordinator, "coordinator"));
    }

    #[test]
    fn resolves_selectors_for_the_local_node_without_a_held_lease() {
        for (patterns, expected_local, expected_peer) in [
            (None, true, true),
            (Some("_all"), true, true),
            (Some("_local"), true, false),
            (Some("_master,_cluster_manager"), false, false),
            (Some("self"), true, false),
            (Some("pe*r"), false, true),
            (Some("_all,ingest:false"), false, false),
        ] {
            let mut selectors = NodeSelectors::new(patterns);
            selectors.prepare(std::iter::empty(), "self").unwrap();
            assert_eq!(selectors.contains_id("self", true), expected_local);
            assert_eq!(selectors.contains_id("peer", false), expected_peer);
        }
    }
}
