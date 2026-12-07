//! The stock security plugin's node settings that matter, followed live from
//! the cluster register: `plugins.security.restapi.*` and
//! `plugins.security.password.*`
//! ([ADR 0170](../../../docs/adr/0170-stored-security-config-and-persisted-security-settings.md)).
//!
//! They are persisted cluster settings, never environment variables. A
//! request reads one `Arc`; nothing here touches the object store, and the
//! register read that already runs sets it.

use std::sync::{Arc, PoisonError, RwLock};

use oss_types::settings::Source;

/// `plugins.security.restapi.allow_securityconfig_modification`.
pub const ALLOW_CONFIG_MODIFICATION: &str =
    "plugins.security.restapi.allow_securityconfig_modification";
/// `plugins.security.restapi.roles_enabled`.
pub const ROLES_ENABLED: &str = "plugins.security.restapi.roles_enabled";
/// The prefix of `plugins.security.restapi.endpoints_disabled.<role>.<ENDPOINT>`.
pub const ENDPOINTS_DISABLED: &str = "plugins.security.restapi.endpoints_disabled.";
/// `plugins.security.password.validation_regex`.
pub const PASSWORD_REGEX: &str = "plugins.security.password.validation_regex";
/// `plugins.security.password.validation_error_message`.
pub const PASSWORD_MESSAGE: &str = "plugins.security.password.validation_error_message";

/// The longest password regular expression a setting may hold.
pub const MAX_REGEX_BYTES: usize = 1024;

/// The most disabled-endpoint entries one node holds.
const MAX_DISABLED: usize = 256;

/// One role's endpoint switched off for some methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disabled {
    /// The role it applies to.
    pub role: String,
    /// The endpoint, lower case: `roles`, `internalusers`...
    pub endpoint: String,
    /// The methods, upper case; `*` is every method.
    pub methods: Vec<String>,
}

/// What the settings said at the last register read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Held {
    /// `PUT` and `PATCH` of `securityconfig` are allowed.
    pub allow_config_write: bool,
    /// Roles that may use the management API besides `all_access`.
    pub roles_enabled: Option<Vec<String>>,
    /// Endpoints a role may not use.
    pub disabled: Vec<Disabled>,
    /// The password rule and its message.
    pub password_regex: Option<String>,
    /// The message shown when the rule refuses.
    pub password_message: Option<String>,
}

/// The security settings a node follows.
#[derive(Debug, Default)]
pub struct SecurityRuntime {
    held: RwLock<Arc<Held>>,
}

fn list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        // ALLOC: one entry per listed name, at each register read that changed it.
        .map(str::to_owned)
        .collect()
}

impl SecurityRuntime {
    /// Settings with nothing read.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// What is in force.
    pub fn current(&self) -> Arc<Held> {
        Arc::clone(&self.held.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Reads the settings from `held`. A password rule that is too long or
    /// is not a regular expression is not put in force.
    pub fn apply(&self, held: &dyn Source) {
        let mut next = Held {
            allow_config_write: held
                .value(ALLOW_CONFIG_MODIFICATION)
                .is_some_and(|v| v.eq_ignore_ascii_case("true")),
            roles_enabled: held.value(ROLES_ENABLED).map(list),
            ..Held::default()
        };
        // The securityconfig endpoints are never disabled by a setting.
        for (key, value) in held.with_prefix(ENDPOINTS_DISABLED) {
            if next.disabled.len() >= MAX_DISABLED {
                break;
            }
            let rest = key.get(ENDPOINTS_DISABLED.len()..).unwrap_or_default();
            let Some((role, endpoint)) = rest.split_once('.') else {
                continue;
            };
            let endpoint = endpoint.to_ascii_lowercase();
            if endpoint.starts_with("securityconfig") {
                continue;
            }
            next.disabled.push(Disabled {
                // ALLOC: one entry per disabled endpoint, bounded by MAX_DISABLED.
                role: role.to_owned(),
                endpoint,
                methods: list(value)
                    .into_iter()
                    .map(|m| m.to_ascii_uppercase())
                    .collect(),
            });
        }
        next.password_regex = held
            .value(PASSWORD_REGEX)
            .filter(|r| !r.is_empty() && r.len() <= MAX_REGEX_BYTES && regex::Regex::new(r).is_ok())
            .map(str::to_owned);
        next.password_message = held.value(PASSWORD_MESSAGE).map(str::to_owned);
        let mut slot = self.held.write().unwrap_or_else(PoisonError::into_inner);
        if **slot != next {
            *slot = Arc::new(next);
        }
    }
}

impl Held {
    /// Whether `roles` may not use `endpoint` with `method`.
    #[must_use]
    pub fn blocks(&self, roles: &[String], endpoint: &str, method: &str) -> bool {
        self.disabled.iter().any(|d| {
            d.endpoint == endpoint
                && roles.contains(&d.role)
                && d.methods.iter().any(|m| m == "*" || m == method)
        })
    }

    /// The `400` reason of a password the rule refuses, if there is a rule.
    #[must_use]
    pub fn password_refusal(&self, password: &str) -> Option<String> {
        let rule = self.password_regex.as_deref()?;
        let regex = regex::Regex::new(rule).ok()?;
        if regex.is_match(password) {
            return None;
        }
        Some(
            self.password_message
                .clone()
                // ALLOC: one message, on a refusal.
                .unwrap_or_else(|| "Password does not match the validation regex".to_owned()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn source(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    // docs/specs/security-parity AC-8
    #[test]
    fn nothing_set_changes_nothing() {
        let rt = SecurityRuntime::new();
        rt.apply(&source(&[]));
        assert_eq!(*rt.current(), Held::default());
    }

    // docs/specs/security-parity AC-8
    #[test]
    fn the_settings_are_read_from_the_register() {
        let rt = SecurityRuntime::new();
        rt.apply(&source(&[
            (ALLOW_CONFIG_MODIFICATION, "true"),
            (ROLES_ENABLED, "ops, admin"),
            (
                "plugins.security.restapi.endpoints_disabled.ops.ROLES",
                "put,DELETE",
            ),
            (
                "plugins.security.restapi.endpoints_disabled.ops.SECURITYCONFIG",
                "*",
            ),
            (PASSWORD_REGEX, "^[a-z]{8,}$"),
            (PASSWORD_MESSAGE, "lower case, eight or more"),
        ]));
        let held = rt.current();
        assert!(held.allow_config_write);
        assert_eq!(
            held.roles_enabled.as_deref(),
            Some(&["ops".to_owned(), "admin".to_owned()][..])
        );
        let ops = vec!["ops".to_owned()];
        assert!(held.blocks(&ops, "roles", "PUT"));
        assert!(!held.blocks(&ops, "roles", "GET"));
        assert!(
            !held.blocks(&ops, "securityconfig", "PUT"),
            "never disabled"
        );
        assert_eq!(
            held.password_refusal("short"),
            Some("lower case, eight or more".to_owned())
        );
        assert_eq!(held.password_refusal("longenough"), None);
    }

    #[test]
    fn a_rule_that_is_not_a_regex_is_not_put_in_force() {
        let rt = SecurityRuntime::new();
        rt.apply(&source(&[(PASSWORD_REGEX, "(unclosed")]));
        assert_eq!(rt.current().password_refusal("x"), None);
        rt.apply(&source(&[(
            PASSWORD_REGEX,
            &"a".repeat(MAX_REGEX_BYTES + 1),
        )]));
        assert_eq!(rt.current().password_regex, None);
    }
}
