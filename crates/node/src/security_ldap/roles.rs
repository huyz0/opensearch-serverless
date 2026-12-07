//! A directory user's roles: from an attribute of the user entry, from the role search, and
//! from the groups those groups belong to, within one login's bounds
//! ([ADR 0142](../../../../docs/adr/0142-ldap-starttls-failover-nested-groups-and-attribute-roles.md)).

use super::client::{Entry, Session};
use super::{LdapSettings, MAX_ROLES, clean, dn, filter};

/// The most role searches one login makes, nested rounds included.
pub const MAX_ROLE_SEARCHES: usize = 16;

/// The roles found so far, deduplicated, and the group DNs whose parents are still unread.
struct Found {
    // ALLOC: at most MAX_ROLES names of at most MAX_NAME_BYTES, one login's.
    roles: Vec<String>,
    // ALLOC: at most MAX_ROLES group DNs a round, one login's.
    groups: Vec<String>,
    // ALLOC: every group DN searched, at most MAX_ROLE_SEARCHES rounds of MAX_ROLES.
    seen: Vec<String>,
}

impl Found {
    fn add(&mut self, role: &str) {
        if self.roles.len() < MAX_ROLES && clean(role) && !self.roles.iter().any(|r| r == role) {
            self.roles.push(role.to_owned());
        }
    }

    fn missing(&self) -> u32 {
        u32::try_from(MAX_ROLES.saturating_sub(self.roles.len())).unwrap_or(0)
    }
}

/// The role a group named `group_dn` gives, read as `role_name` says.
fn role_of_dn(group_dn: &str, role_name: &str) -> String {
    if role_name.eq_ignore_ascii_case("dn") {
        return group_dn.to_owned();
    }
    dn::first_value(group_dn, role_name).unwrap_or_else(|| group_dn.to_owned())
}

/// The roles of `user`. `rebind` binds the session back as the service account before the
/// first role search. `None` when a search fails, so the login fails with it.
pub(super) fn of(
    s: &LdapSettings,
    session: &mut Session,
    user: &Entry,
    rebind: impl FnOnce(&mut Session) -> bool,
) -> Option<Vec<String>> {
    let mut found = Found {
        roles: Vec::new(),
        groups: Vec::new(),
        seen: Vec::new(),
    };
    if let Some(attribute) = &s.user_role_attribute {
        for value in user.all(attribute).take(MAX_ROLES) {
            if dn::is_dn(value) {
                found.add(&role_of_dn(value, &s.role_name));
                found.groups.push(value.to_owned());
            } else {
                found.add(value);
            }
        }
    }
    let Some(base) = &s.role_base else {
        return Some(found.roles);
    };
    if !rebind(session) {
        return None;
    }
    let mut searches = 1usize;
    let first = filter::encode(&filter::fill(&s.role_search, &user.dn))?;
    read_groups(s, session, base, &first, &mut found)?;
    for _ in 0..s.nested_depth {
        let round: Vec<String> = std::mem::take(&mut found.groups)
            .into_iter()
            .filter(|g| !found.seen.contains(g))
            .collect();
        if round.is_empty() || found.missing() == 0 {
            break;
        }
        found.seen.extend(round.iter().cloned());
        for packed in pack(&s.role_search, &round) {
            searches = searches.checked_add(1)?;
            if searches > MAX_ROLE_SEARCHES || found.missing() == 0 {
                return Some(found.roles);
            }
            read_groups(s, session, base, &filter::encode(&packed)?, &mut found)?;
        }
    }
    Some(found.roles)
}

/// One role search: each group found adds its role and waits for the next round.
fn read_groups(
    s: &LdapSettings,
    session: &mut Session,
    base: &str,
    find: &[u8],
    found: &mut Found,
) -> Option<()> {
    let groups = session.search(base, find, &[&s.role_name], found.missing())?;
    for group in groups.iter().take(MAX_ROLES) {
        let role = if s.role_name.eq_ignore_ascii_case("dn") {
            Some(group.dn.as_str())
        } else {
            group.first(&s.role_name)
        };
        if let Some(role) = role {
            found.add(role);
        }
        if !group.dn.is_empty() && found.groups.len() < MAX_ROLES {
            found.groups.push(group.dn.clone());
        }
    }
    Some(())
}

/// `role_search` filled with each of `dns`, ORed together in filters no longer than the
/// filter bound; a DN too long for any filter is left out.
fn pack(role_search: &str, dns: &[String]) -> Vec<String> {
    // ALLOC: at most MAX_ROLES filters of at most MAX_FILTER_BYTES, one login's.
    let mut out = Vec::new();
    let mut current = String::new();
    for group in dns {
        let one = filter::fill(role_search, group);
        if one.len().saturating_add(3) > filter::MAX_FILTER_BYTES {
            continue;
        }
        if current.len().saturating_add(one.len()).saturating_add(3) > filter::MAX_FILTER_BYTES {
            out.push(format!("(|{current})"));
            current.clear();
        }
        current.push_str(&one);
    }
    if !current.is_empty() {
        out.push(format!("(|{current})"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/security-parity AC-32
    #[test]
    fn group_dns_are_escaped_and_packed_under_the_filter_bound() {
        let dns: Vec<String> = (0..60)
            .map(|i| format!("cn=group-{i:03}*(x),ou=groups,dc=example,dc=org"))
            .collect();
        let packed = pack("(member={0})", &dns);
        assert!(packed.len() > 1, "{} filters", packed.len());
        for f in &packed {
            assert!(f.len() <= filter::MAX_FILTER_BYTES, "{}", f.len());
            assert!(filter::encode(f).is_some(), "{f}");
            assert!(!f.contains("*(x)"), "a DN is escaped: {f}");
        }
        let total: usize = packed.iter().map(|f| f.matches("(member=").count()).sum();
        assert_eq!(total, 60);
        let huge = vec!["cn=".to_owned() + &"y".repeat(3000)];
        assert!(pack("(member={0})", &huge).is_empty());
        assert_eq!(role_of_dn("cn=ops,dc=x", "cn"), "ops");
        assert_eq!(role_of_dn("cn=ops,dc=x", "dn"), "cn=ops,dc=x");
        assert_eq!(role_of_dn("ou=ops,dc=x", "cn"), "ou=ops,dc=x");
    }
}
