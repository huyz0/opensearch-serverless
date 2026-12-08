//! The stock security plugin's node settings that matter, followed live from
//! the cluster register: `plugins.security.restapi.*` and
//! `plugins.security.password.*`
//! ([ADR 0170](../../../docs/adr/0170-stored-security-config-and-persisted-security-settings.md)).
//!
//! They are persisted cluster settings, never environment variables. A
//! request reads one `Arc`; nothing here touches the object store, and the
//! register read that already runs sets it.

use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use oss_types::settings::Source;

/// `plugins.security.restapi.allow_securityconfig_modification`.
pub const ALLOW_CONFIG_MODIFICATION: &str =
    "plugins.security.restapi.allow_securityconfig_modification";
/// `plugins.security.restapi.roles_enabled`.
pub const ROLES_ENABLED: &str = "plugins.security.restapi.roles_enabled";
/// The prefix of `plugins.security.restapi.endpoints_disabled.<role>.<ENDPOINT>`.
pub const ENDPOINTS_DISABLED: &str = "plugins.security.restapi.endpoints_disabled.";
/// `plugins.security.restapi.admin.enabled`: roles may grant the `restapi:admin/*` actions,
/// such as reading the certificates.
pub const ADMIN_API_ENABLED: &str = "plugins.security.restapi.admin.enabled";
/// `plugins.security.ssl_cert_reload_enabled`: `PUT api/ssl/{certType}/reloadcerts` reloads.
pub const CERT_RELOAD_ENABLED: &str = "plugins.security.ssl_cert_reload_enabled";
/// `plugins.security.ssl.http.enforce_cert_reload_dn_verification`: a reload keeps the names.
pub const CERT_RELOAD_SAME_NAMES: &str =
    "plugins.security.ssl.http.enforce_cert_reload_dn_verification";
/// `plugins.security.password.validation_regex`.
pub const PASSWORD_REGEX: &str = "plugins.security.password.validation_regex";
/// `plugins.security.password.validation_error_message`.
pub const PASSWORD_MESSAGE: &str = "plugins.security.password.validation_error_message";

/// `plugins.security.audit.type`: the sinks, a list (`internal_opensearch`, `log4j`...).
pub const AUDIT_TYPE: &str = "plugins.security.audit.type";
/// `plugins.security.audit.config.window_seconds`: how long events gather into one batch.
pub const AUDIT_WINDOW: &str = "plugins.security.audit.config.window_seconds";
/// The window when none is set, in seconds.
pub const DEFAULT_AUDIT_WINDOW_SECS: u64 = 60;
/// The shortest and longest window a setting may ask for, in seconds.
pub const AUDIT_WINDOW_RANGE: (u64, u64) = (5, 300);

/// `plugins.security.audit.config.webhook.url`.
pub const WEBHOOK_URL: &str = "plugins.security.audit.config.webhook.url";
/// `plugins.security.audit.config.webhook.allow_http`: post to `http` addresses.
pub const WEBHOOK_PLAIN: &str = "plugins.security.audit.config.webhook.allow_http";
/// `plugins.security.audit.config.webhook.allow_private`: reach private, loopback and link-local addresses.
pub const WEBHOOK_PRIVATE: &str = "plugins.security.audit.config.webhook.allow_private";

/// `plugins.security.authcz.on_behalf_of.enabled`: on-behalf-of tokens are minted and accepted (default true).
pub const OBO_ENABLED: &str = "plugins.security.authcz.on_behalf_of.enabled";

/// The Kerberos acceptor principals (docs/adr/0192): stock's list setting.
pub const KERBEROS_PRINCIPALS: &str = "plugins.security.kerberos.acceptor_principal";
/// The clock difference a Kerberos authenticator may have (docs/adr/0192): `30s`, `5m`, `1h`.
pub const KERBEROS_SKEW: &str = "plugins.security.kerberos.clock_skew";
/// The clock skew when none is set, in seconds, as Kerberos libraries default it.
pub const DEFAULT_KERBEROS_SKEW_SECS: i64 = 300;
/// The largest clock skew taken, in seconds.
pub const MAX_KERBEROS_SKEW_SECS: i64 = 3600;
/// The most acceptor principals held.
pub const MAX_KERBEROS_PRINCIPALS: usize = 16;

/// Whether `key` is a setting only the security administrator writes and a snapshot restore
/// never sets: the SAML domain's (ADR 0146), the Kerberos acceptor's (ADR 0192) and the authentication
/// domains' and audit log's node settings (ADR 0191), and the stock repository roots, which
/// bound what a restore may read and an export may write.
#[must_use]
pub fn admin_only_setting(key: &str) -> bool {
    key.starts_with(SAML_PREFIX)
        || crate::settings::snapshots::ROOT_KEYS.contains(&key)
        || key == KERBEROS_PRINCIPALS
        || key == KERBEROS_SKEW
        || crate::security_setting::knobs::is_knob(key)
}

/// Seconds of a Kerberos clock skew: a whole number of `s`, `m` or `h`, from 1 s to an hour.
#[must_use]
pub fn kerberos_skew(value: &str) -> Option<i64> {
    let value = value.trim();
    let (digits, unit) = value.split_at(value.len().checked_sub(1)?);
    let scale = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => return None,
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) || digits.len() > 5 {
        return None;
    }
    digits
        .parse::<i64>()
        .ok()?
        .checked_mul(scale)
        .filter(|s| (1..=MAX_KERBEROS_SKEW_SECS).contains(s))
}

/// The prefix of the SAML domain's settings (docs/adr/0146): `plugins.security.saml.idp.metadata_url`...
pub const SAML_PREFIX: &str = "plugins.security.saml.";
/// The most SAML settings one node holds.
const MAX_SAML: usize = 32;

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// `PUT` and `PATCH` of `securityconfig` are allowed.
    pub allow_config_write: bool,
    /// Roles that may use the management API besides `all_access`.
    pub roles_enabled: Option<Vec<String>>,
    /// Endpoints a role may not use.
    pub disabled: Vec<Disabled>,
    /// Roles may grant the `restapi:admin/*` actions.
    pub admin_api: bool,
    /// Certificates may be reloaded from their files.
    pub cert_reload: bool,
    /// A reload must keep the loaded subject DNs, issuer DNs and SANs.
    pub cert_reload_same_names: bool,
    /// The password rule and its message.
    pub password_regex: Option<String>,
    /// The message shown when the rule refuses.
    pub password_message: Option<String>,
    /// Whether audit events are indexed (`internal_opensearch` is a listed sink).
    pub audit_index: bool,
    /// Seconds events gather into one indexed batch.
    pub audit_window_secs: u64,
    /// The webhook address, when `webhook` is a listed sink.
    pub audit_webhook: Option<String>,
    /// Whether the webhook may use `http`.
    pub audit_webhook_plain: bool,
    /// Whether the webhook may reach private addresses.
    pub audit_webhook_private: bool,
    /// On-behalf-of tokens are minted and accepted.
    pub obo_enabled: bool,
    /// The `plugins.security.saml.*` values, sorted by key, read by the SAML domain.
    pub saml: Vec<(String, String)>,
    /// The Kerberos acceptor principals.
    pub kerberos_principals: Vec<String>,
    /// The Kerberos clock skew, in seconds.
    pub kerberos_skew_secs: i64,
    /// How long a snapshot of the security configuration is used, in milliseconds, when the
    /// register sets it.
    pub refresh_millis: Option<u64>,
    /// How many audit events may wait for the log, when the register sets it.
    pub audit_queue: Option<usize>,
}

/// Called with the settings each time they change.
type Listener = Box<dyn Fn(&Held) + Send + Sync>;

/// The security settings a node follows.
#[derive(Default)]
pub struct SecurityRuntime {
    held: RwLock<Arc<Held>>,
    listener: OnceLock<Listener>,
}

impl std::fmt::Debug for SecurityRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecurityRuntime")
            .field("held", &self.current())
            .finish_non_exhaustive()
    }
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

impl Default for Held {
    fn default() -> Self {
        Self {
            allow_config_write: false,
            roles_enabled: None,
            disabled: Vec::new(),
            admin_api: false,
            cert_reload: false,
            cert_reload_same_names: true,
            password_regex: None,
            password_message: None,
            audit_index: false,
            audit_window_secs: DEFAULT_AUDIT_WINDOW_SECS,
            audit_webhook: None,
            audit_webhook_plain: false,
            audit_webhook_private: false,
            obo_enabled: true,
            saml: Vec::new(),
            kerberos_principals: Vec::new(),
            kerberos_skew_secs: DEFAULT_KERBEROS_SKEW_SECS,
            refresh_millis: None,
            audit_queue: None,
        }
    }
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

    /// Calls `listener` with what is in force now and after each change, on the thread that
    /// applied it; two changes applied on two threads may reach it in either order, so it
    /// should read [`SecurityRuntime::current`] again. Gives `false`, and sets nothing, when a
    /// listener is already set.
    #[must_use]
    pub fn on_change(&self, listener: Listener) -> bool {
        if self.listener.set(listener).is_err() {
            return false;
        }
        if let Some(listener) = self.listener.get() {
            listener(&self.current());
        }
        true
    }

    /// Reads the settings from `held`. A password rule that is too long or
    /// is not a regular expression is not put in force.
    pub fn apply(&self, held: &dyn Source) {
        let mut next = Held {
            allow_config_write: held
                .value(ALLOW_CONFIG_MODIFICATION)
                .is_some_and(|v| v.eq_ignore_ascii_case("true")),
            roles_enabled: held.value(ROLES_ENABLED).map(list),
            admin_api: held
                .value(ADMIN_API_ENABLED)
                .is_some_and(|v| v.eq_ignore_ascii_case("true")),
            cert_reload: held
                .value(CERT_RELOAD_ENABLED)
                .is_some_and(|v| v.eq_ignore_ascii_case("true")),
            cert_reload_same_names: !held
                .value(CERT_RELOAD_SAME_NAMES)
                .is_some_and(|v| v.eq_ignore_ascii_case("false")),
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
        next.obo_enabled = !held
            .value(OBO_ENABLED)
            .is_some_and(|v| v.eq_ignore_ascii_case("false"));
        // A value the setting refuses is skipped: the start's value stays.
        next.refresh_millis = held
            .value(crate::security_setting::knobs::REFRESH_MILLIS.key())
            .and_then(|v| crate::security_setting::knobs::REFRESH_MILLIS.parse(v).ok())
            .and_then(|n| u64::try_from(n).ok());
        next.audit_queue = held
            .value(crate::security_setting::knobs::AUDIT_QUEUE.key())
            .and_then(|v| crate::security_setting::knobs::AUDIT_QUEUE.parse(v).ok())
            .and_then(|n| usize::try_from(n).ok());
        next.password_message = held.value(PASSWORD_MESSAGE).map(str::to_owned);
        next.audit_index = held
            .value(AUDIT_TYPE)
            .is_some_and(|v| list(v).iter().any(|t| t == "internal_opensearch"));
        next.audit_webhook = held
            .value(AUDIT_TYPE)
            .filter(|v| list(v).iter().any(|t| t == "webhook"))
            .and_then(|_| held.value(WEBHOOK_URL))
            .filter(|u| !u.is_empty())
            .map(str::to_owned);
        let on = |key: &str| {
            held.value(key)
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        };
        next.audit_webhook_plain = on(WEBHOOK_PLAIN);
        next.audit_webhook_private = on(WEBHOOK_PRIVATE);
        next.audit_window_secs = held
            .value(AUDIT_WINDOW)
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|w| (AUDIT_WINDOW_RANGE.0..=AUDIT_WINDOW_RANGE.1).contains(w))
            .unwrap_or(DEFAULT_AUDIT_WINDOW_SECS);
        next.kerberos_principals = held
            .value(KERBEROS_PRINCIPALS)
            .map(list)
            .unwrap_or_default();
        next.kerberos_principals.truncate(MAX_KERBEROS_PRINCIPALS);
        next.kerberos_skew_secs = held
            .value(KERBEROS_SKEW)
            .and_then(kerberos_skew)
            .unwrap_or(DEFAULT_KERBEROS_SKEW_SECS);
        let mut saml = held.with_prefix(SAML_PREFIX);
        saml.sort_unstable();
        next.saml = saml
            .into_iter()
            .take(MAX_SAML)
            // ALLOC: at most MAX_SAML pairs, at each register read.
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        let changed = {
            let mut slot = self.held.write().unwrap_or_else(PoisonError::into_inner);
            if **slot == next {
                None
            } else {
                *slot = Arc::new(next);
                Some(Arc::clone(&slot))
            }
        };
        if let (Some(now), Some(listener)) = (changed, self.listener.get()) {
            listener(&now);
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

    #[test]
    fn the_refresh_and_audit_queue_follow_the_register_and_skip_a_bad_value() {
        let rt = SecurityRuntime::new();
        rt.apply(&source(&[
            ("serverless.security.refresh_millis", "2500"),
            ("serverless.security.audit.queue_size", "64"),
        ]));
        assert_eq!(rt.current().refresh_millis, Some(2500));
        assert_eq!(rt.current().audit_queue, Some(64));
        rt.apply(&source(&[
            ("serverless.security.refresh_millis", "10"),
            ("serverless.security.audit.queue_size", "many"),
        ]));
        assert_eq!(rt.current().refresh_millis, None, "below the bound");
        assert_eq!(rt.current().audit_queue, None, "no number");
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

    // docs/specs/security-parity AC-65
    #[test]
    fn the_admin_api_switch_is_read_and_off_unless_true() {
        let rt = SecurityRuntime::new();
        assert!(!rt.current().admin_api);
        rt.apply(&source(&[(ADMIN_API_ENABLED, "TRUE")]));
        assert!(rt.current().admin_api);
        rt.apply(&source(&[(ADMIN_API_ENABLED, "yes")]));
        assert!(!rt.current().admin_api);
    }

    // docs/specs/security-parity AC-67
    #[test]
    fn reload_is_off_and_keeps_the_names_unless_set_otherwise() {
        let rt = SecurityRuntime::new();
        assert!(!rt.current().cert_reload);
        assert!(rt.current().cert_reload_same_names);
        rt.apply(&source(&[
            (CERT_RELOAD_ENABLED, "true"),
            (CERT_RELOAD_SAME_NAMES, "FALSE"),
        ]));
        assert!(rt.current().cert_reload);
        assert!(!rt.current().cert_reload_same_names);
        rt.apply(&source(&[(CERT_RELOAD_SAME_NAMES, "no")]));
        assert!(!rt.current().cert_reload, "unset again");
        assert!(
            rt.current().cert_reload_same_names,
            "only false turns it off"
        );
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

    // docs/specs/security-parity AC-59
    #[test]
    fn the_saml_settings_reach_the_listener_once_a_change() {
        use std::sync::Mutex;
        let rt = SecurityRuntime::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        assert!(rt.on_change(Box::new(move |h| log.lock().unwrap().push(h.saml.clone()))));
        assert!(!rt.on_change(Box::new(|_| {})), "one listener");
        let url = "plugins.security.saml.idp.metadata_url";
        rt.apply(&source(&[(url, "https://idp/md"), (ROLES_ENABLED, "ops")]));
        rt.apply(&source(&[(url, "https://idp/md"), (ROLES_ENABLED, "ops")]));
        rt.apply(&source(&[]));
        let seen = seen.lock().unwrap();
        assert_eq!(
            *seen,
            vec![
                Vec::new(),
                vec![(url.to_owned(), "https://idp/md".to_owned())],
                Vec::new(),
            ],
            "now, then each change, never an unchanged read"
        );
    }
}
