//! The editable `securityconfig`: the one stored document that says which
//! authentication domains are on, in what order, and a few switches the
//! plugin keeps beside them.
//!
//! The document holds no secret and no endpoint: a signing key, a discovery
//! URL and a directory address stay node settings, so a stored document can
//! turn a domain the node has on or off and reorder it, never invent one.
//! The static administrator never reads this document
//! ([ADR 0170](../../../../docs/adr/0170-stored-security-config-and-persisted-security-settings.md)).

use oss_doc::mapping::json::{Json, parse, write_str};

use super::Answer;

/// The longest stored configuration.
pub const MAX_CONFIG_BYTES: usize = 64 * 1024;

/// The most `skip_users` names one domain may list.
pub const MAX_SKIP_USERS: usize = 256;

/// The longest name in `skip_users`.
pub const MAX_SKIP_NAME: usize = 256;

/// The keys under `dynamic` the plugin has; anything else is refused.
const DYNAMIC_KEYS: [&str; 16] = [
    "api_tokens",
    "auth_failure_listeners",
    "authc",
    "authz",
    "disable_intertransport_auth",
    "disable_rest_auth",
    "do_not_fail_on_forbidden",
    "do_not_fail_on_forbidden_empty",
    "filtered_alias_mode",
    "hosts_resolver_mode",
    "http",
    "kibana",
    "multi_rolespan_enabled",
    "on_behalf_of",
    "privileges_evaluation_ignore_unauthorized_indices",
    "respect_request_indices_options",
];

/// The kind of an authentication domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainKind {
    /// HTTP basic against the internal users.
    Basic,
    /// HTTP basic against a directory.
    Ldap,
    /// A bearer token signed with a configured key.
    Jwt,
    /// A bearer token from an OpenID Connect provider.
    Openid,
    /// A bearer token exchanged for a SAML response.
    Saml,
    /// A Kerberos ticket in a SPNEGO token (docs/adr/0192).
    Kerberos,
}

/// What one stored domain says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Domain {
    /// The domain's name.
    pub name: String,
    /// What it authenticates.
    pub kind: DomainKind,
    /// Whether it is tried at all.
    pub http_enabled: bool,
    /// Where it comes in the chain.
    pub order: i64,
    /// Whether it asks the client for credentials.
    pub challenge: bool,
    /// Users it never authenticates.
    pub skip_users: Vec<String>,
    /// A Kerberos domain's `strip_realm_from_principal` (default true): the user is
    /// `alice/admin`, not `alice/admin@EXAMPLE.COM`.
    pub strip_realm: bool,
}

/// The stored configuration as a node holds it: none, or the validated
/// `dynamic` object.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StoredConfig {
    dynamic: Option<Json>,
    domains: Vec<Domain>,
}

impl Eq for StoredConfig {}

pub(super) fn bad(message: &str) -> Answer {
    // ALLOC: error path; one message.
    let mut text = String::new();
    write_str(&mut text, message);
    Answer {
        status: 400,
        // ALLOC: error path; one message.
        body: format!(r#"{{"status":"error","reason":{text}}}"#),
    }
}

fn kind_of(name: &str, domain: &Json) -> Result<DomainKind, Answer> {
    let text = |at: &Json, key: &str| match at.get(key) {
        Some(Json::Str(s)) => Some(s.clone()),
        _ => None,
    };
    let authenticator = domain.get("http_authenticator");
    let kind = authenticator.and_then(|a| text(a, "type"));
    let backend = domain
        .get("authentication_backend")
        .and_then(|b| text(b, "type"));
    match (kind.as_deref(), backend.as_deref()) {
        (Some("basic"), Some("ldap")) => Ok(DomainKind::Ldap),
        (Some("basic"), None | Some("intern" | "internal")) => Ok(DomainKind::Basic),
        (Some("jwt"), _) => Ok(DomainKind::Jwt),
        (Some("openid"), _) => Ok(DomainKind::Openid),
        (Some("saml"), _) => Ok(DomainKind::Saml),
        (Some("kerberos"), _) => Ok(DomainKind::Kerberos),
        // ALLOC: error path; one message.
        (Some(other), _) => Err(bad(&format!(
            "authc domain [{name}] has an authenticator of type [{other}] that this server does not provide"
        ))),
        // ALLOC: error path; one message.
        (None, _) => Err(bad(&format!(
            "authc domain [{name}] has no http_authenticator type"
        ))),
    }
}

fn domain_of(name: &str, doc: &Json) -> Result<Domain, Answer> {
    if !matches!(doc, Json::Obj(_)) {
        // ALLOC: error path; one message.
        return Err(bad(&format!("authc domain [{name}] is not an object")));
    }
    let kind = kind_of(name, doc)?;
    // SAML is configured by persisted cluster settings, never this document (docs/adr/0146).
    if kind == DomainKind::Saml
        && doc
            .get("http_authenticator")
            .and_then(|a| a.get("config"))
            .is_some_and(|c| !matches!(c, Json::Obj(members) if members.is_empty()))
    {
        // ALLOC: error path; one message.
        return Err(bad(&format!(
            "authc domain [{name}] is a saml domain with a config: set it with the plugins.security.saml.* cluster settings, and the exchange key with OSS_SECURITY_SAML_EXCHANGE_KEY on every node"
        )));
    }
    let kerberos = super::stored_kerberos::kerberos_config(name, kind, doc)?;
    let flag = |at: &Json, key: &str, default: bool| match at.get(key) {
        None => Ok(default),
        Some(Json::Bool(b)) => Ok(*b),
        // ALLOC: error path; one message.
        Some(_) => Err(bad(&format!(
            "[{key}] of authc domain [{name}] is not a boolean"
        ))),
    };
    let order = match doc.get("order") {
        None => 0,
        Some(Json::Num(n)) => n
            .parse::<i64>()
            .ok()
            .filter(|o| (0..=10_000).contains(o))
            // ALLOC: error path; one message.
            .ok_or_else(|| bad(&format!("[order] of authc domain [{name}] is 0 to 10000")))?,
        // ALLOC: error path; one message.
        Some(_) => {
            return Err(bad(&format!(
                "[order] of authc domain [{name}] is not a number"
            )));
        }
    };
    let challenge = match doc.get("http_authenticator") {
        Some(a) => flag(a, "challenge", false)?,
        None => false,
    };
    let skip_users = match doc.get("skip_users") {
        // ALLOC: one list a domain, at most MAX_SKIP_USERS names, once a write or refresh.
        None => Vec::new(),
        Some(Json::Arr(items)) if items.len() <= MAX_SKIP_USERS => {
            // ALLOC: see above.
            let mut names = Vec::new();
            for item in items {
                match item {
                    Json::Str(s) if s.len() <= MAX_SKIP_NAME => names.push(s.clone()),
                    // ALLOC: error path; one message.
                    _ => {
                        return Err(bad(&format!(
                            "[skip_users] of authc domain [{name}] holds names of at most {MAX_SKIP_NAME} bytes"
                        )));
                    }
                }
            }
            names
        }
        // ALLOC: error path; one message.
        Some(_) => {
            return Err(bad(&format!(
                "[skip_users] of authc domain [{name}] is a list of at most {MAX_SKIP_USERS} names"
            )));
        }
    };
    Ok(Domain {
        // ALLOC: one name a domain, at most the 64 KiB document.
        name: name.to_owned(),
        kind,
        http_enabled: flag(doc, "http_enabled", true)?,
        order,
        challenge,
        skip_users,
        strip_realm: kerberos,
    })
}

/// A body's `dynamic` object: the body is `{"dynamic":{...}}` or the
/// recorded answer's `{"config":{"dynamic":{...}}}`.
fn dynamic_of(doc: Json) -> Option<Json> {
    let doc = match doc.get("config") {
        Some(inner) => inner.clone(),
        None => doc,
    };
    doc.get("dynamic").cloned()
}

fn check_dynamic(dynamic: &Json) -> Result<Vec<Domain>, Answer> {
    let Json::Obj(members) = dynamic else {
        return Err(bad("[dynamic] is not an object"));
    };
    for (key, value) in members {
        if !DYNAMIC_KEYS.contains(&key.as_str()) {
            // ALLOC: error path; one message.
            return Err(bad(&format!("Unrecognized field [{key}] of [dynamic]")));
        }
        let boolean = matches!(
            key.as_str(),
            "do_not_fail_on_forbidden"
                | "do_not_fail_on_forbidden_empty"
                | "multi_rolespan_enabled"
                | "disable_intertransport_auth"
                | "disable_rest_auth"
                | "privileges_evaluation_ignore_unauthorized_indices"
                | "respect_request_indices_options"
        );
        if boolean && !matches!(value, Json::Bool(_)) {
            // ALLOC: error path; one message.
            return Err(bad(&format!("[{key}] is not a boolean")));
        }
        if key == "filtered_alias_mode"
            && !matches!(value, Json::Str(s) if ["disallow", "warn", "nowarn"].contains(&s.as_str()))
        {
            return Err(bad("[filtered_alias_mode] is disallow, warn or nowarn"));
        }
    }
    // ALLOC: one entry a stored domain, bounded by the 64 KiB document.
    let mut domains = Vec::new();
    match dynamic.get("authc") {
        None => {}
        Some(Json::Obj(entries)) => {
            for (name, doc) in entries {
                domains.push(domain_of(name, doc)?);
            }
        }
        Some(_) => return Err(bad("[authc] is not an object")),
    }
    Ok(domains)
}

impl StoredConfig {
    /// A body of `PUT securityconfig/config` checked, or why it is refused.
    ///
    /// # Errors
    ///
    /// The `400` of a body that is not JSON, is too long, has a key the
    /// plugin does not, or names a domain type this server does not provide.
    pub fn from_body(body: &[u8]) -> Result<Self, Answer> {
        if body.len() > MAX_CONFIG_BYTES {
            return Err(bad("The configuration is too long"));
        }
        let doc = parse(body).map_err(|_| bad("Wrong request body"))?;
        let dynamic = dynamic_of(doc).ok_or_else(|| bad("Missing field [dynamic]"))?;
        let domains = check_dynamic(&dynamic)?;
        Ok(Self {
            dynamic: Some(dynamic),
            domains,
        })
    }

    /// The configuration a stored document holds. A document that does not
    /// check is no configuration: the node serves the defaults rather than
    /// refuse every request over a stored mistake.
    #[must_use]
    pub fn from_stored(bytes: &[u8]) -> Self {
        Self::from_body(bytes).unwrap_or_default()
    }

    /// The text to store: the `dynamic` object, in a `config` wrapper.
    #[must_use]
    pub fn to_stored(&self) -> Option<String> {
        self.dynamic
            .as_ref()
            // ALLOC: one copy of the document, at most 64 KiB, per write.
            .map(|d| format!(r#"{{"config":{{"dynamic":{}}}}}"#, d.to_json()))
    }

    /// Whether anything is stored.
    #[must_use]
    pub fn is_stored(&self) -> bool {
        self.dynamic.is_some()
    }

    /// The stored `dynamic` object.
    #[must_use]
    pub fn dynamic(&self) -> Option<&Json> {
        self.dynamic.as_ref()
    }

    /// Whether a domain of `kind` may authenticate `user`. With nothing
    /// stored every domain the node has is on. With a stored `authc` only the
    /// kinds it lists, enabled, and not skipping `user`, are.
    #[must_use]
    pub fn allows(&self, kind: DomainKind, user: Option<&str>) -> bool {
        if self.dynamic.is_none() || self.dynamic.as_ref().and_then(|d| d.get("authc")).is_none() {
            return true;
        }
        self.domains.iter().any(|d| {
            d.kind == kind
                && d.http_enabled
                && user.is_none_or(|u| !d.skip_users.iter().any(|s| s == u))
        })
    }

    /// The first enabled Kerberos domain, in order, when one is stored.
    #[must_use]
    pub fn kerberos(&self) -> Option<&Domain> {
        self.domains
            .iter()
            .filter(|d| d.kind == DomainKind::Kerberos && d.http_enabled)
            .min_by_key(|d| d.order)
    }

    /// The domains that ask the client for credentials, in order.
    #[must_use]
    pub fn domains(&self) -> &[Domain] {
        &self.domains
    }

    /// `do_not_fail_on_forbidden`, as stored.
    #[must_use]
    pub fn flag(&self, key: &str, default: bool) -> bool {
        match self.dynamic.as_ref().and_then(|d| d.get(key)) {
            Some(Json::Bool(b)) => *b,
            _ => default,
        }
    }
}

fn put(members: &mut Vec<(String, Json)>, key: &str, value: Json) {
    match members.iter_mut().find(|(k, _)| k == key) {
        Some((_, slot)) => *slot = value,
        // ALLOC: one member a key, once per answer.
        None => members.push((key.to_owned(), value)),
    }
}

fn obj(value: &mut Json) -> Option<&mut Vec<(String, Json)>> {
    match value {
        Json::Obj(members) => Some(members),
        _ => None,
    }
}

impl StoredConfig {
    /// The answer `GET securityconfig` gives: `base` (what the node's own
    /// settings give, one domain for each it has) with the stored
    /// configuration laid over it. A stored domain overlays the node's
    /// domain of its kind (its name, `http_enabled`, `order`, `challenge` and
    /// `skip_users`; the keys and endpoints stay the node's); a kind the node
    /// has and the stored `authc` omits is listed switched off; a stored
    /// domain of a kind the node does not have is not listed.
    #[must_use]
    pub fn overlay(&self, base: &str) -> String {
        let (Some(stored), Ok(mut answer)) = (&self.dynamic, parse(base.as_bytes())) else {
            // ALLOC: one answer a request.
            return base.to_owned();
        };
        let Some(dynamic) = answer.get("config").and_then(|c| c.get("dynamic")).cloned() else {
            // ALLOC: one answer a request.
            return base.to_owned();
        };
        let mut dynamic = dynamic;
        let Json::Obj(stored_members) = stored else {
            // ALLOC: one answer a request.
            return base.to_owned();
        };
        if let Some(members) = obj(&mut dynamic) {
            for (key, value) in stored_members {
                if key != "authc" {
                    put(members, key, value.clone());
                }
            }
            let base_authc =
                members
                    .iter()
                    .find(|(k, _)| k == "authc")
                    .and_then(|(_, v)| match v {
                        Json::Obj(m) => Some(m.clone()),
                        _ => None,
                    });
            if stored.get("authc").is_some()
                && let Some(base_authc) = base_authc
            {
                let effective = self.effective_authc(&base_authc);
                put(members, "authc", Json::Obj(effective));
            }
        }
        if let Some(config) = obj(&mut answer).and_then(|a| {
            a.iter_mut()
                .find(|(k, _)| k == "config")
                .and_then(|(_, v)| obj(v))
        }) {
            put(config, "dynamic", dynamic);
        }
        answer.to_json()
    }

    fn effective_authc(&self, base: &[(String, Json)]) -> Vec<(String, Json)> {
        // ALLOC: one entry a domain, once an answer.
        let mut out: Vec<(String, Json)> = Vec::new();
        // ALLOC: one entry a domain, once an answer.
        let mut covered: Vec<DomainKind> = Vec::new();
        for domain in &self.domains {
            let Some((_, mut entry)) = base
                .iter()
                .find(|(n, d)| kind_of(n, d).is_ok_and(|k| k == domain.kind))
                .cloned()
            else {
                continue;
            };
            covered.push(domain.kind);
            if let Some(members) = obj(&mut entry) {
                put(members, "http_enabled", Json::Bool(domain.http_enabled));
                // ALLOC: one number, once an answer.
                put(members, "order", Json::Num(domain.order.to_string()));
                if !domain.skip_users.is_empty() {
                    put(
                        members,
                        "skip_users",
                        // ALLOC: one entry a skipped name, at most MAX_SKIP_USERS.
                        Json::Arr(domain.skip_users.iter().cloned().map(Json::Str).collect()),
                    );
                }
                if let Some(auth) = members
                    .iter_mut()
                    .find(|(k, _)| k == "http_authenticator")
                    .and_then(|(_, v)| obj(v))
                {
                    put(auth, "challenge", Json::Bool(domain.challenge));
                }
            }
            out.push((domain.name.clone(), entry));
        }
        for (name, mut entry) in base.iter().cloned() {
            let Ok(kind) = kind_of(&name, &entry) else {
                continue;
            };
            if covered.contains(&kind) {
                continue;
            }
            if let Some(members) = obj(&mut entry) {
                put(members, "http_enabled", Json::Bool(false));
            }
            out.push((name, entry));
        }
        out
    }
}
