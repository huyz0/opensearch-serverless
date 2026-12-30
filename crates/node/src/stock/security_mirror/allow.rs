//! What the security config mirror copies from each of the stock cluster's
//! security documents: only the fields the Rust evaluator reads, so a field
//! the plugin adds later, or one holding a secret, is never copied (ADR 0218,
//! section 10).
//!
//! Each document is `{"<type>": "<base64 JSON>"}`; the JSON holds `_meta`
//! and one entry per name. `audit` is never read.

use base64::Engine as _;
use serde_json::{Map, Value};

/// The format number every document of the stock cluster carries.
const CONFIG_VERSION: u64 = 2;

/// Why a document refuses the whole read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Not `{"<type>": "<base64 JSON object>"}`.
    Shape(&'static str),
    /// `_meta.config_version` is not 2.
    Version,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shape(what) => write!(f, "the security document is not one: {what}"),
            Self::Version => write!(
                f,
                "the security document's config_version is not {CONFIG_VERSION}"
            ),
        }
    }
}

/// The entries of the stored document `source` of type `kind`, cut to what
/// the evaluator reads.
///
/// # Errors
///
/// As [`Refused`] says.
pub(crate) fn allowed(kind: &str, source: &[u8]) -> Result<Map<String, Value>, Refused> {
    let outer: Value = serde_json::from_slice(source).map_err(|_| Refused::Shape("not JSON"))?;
    let Some(Value::String(encoded)) = outer.get(kind) else {
        return Err(Refused::Shape("no base64 value under its type"));
    };
    let inner = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| Refused::Shape("not base64"))?;
    let Ok(Value::Object(entries)) = serde_json::from_slice(&inner) else {
        return Err(Refused::Shape("not a JSON object"));
    };
    let version = entries
        .get("_meta")
        .and_then(|m| m.get("config_version"))
        .and_then(Value::as_u64);
    if version != Some(CONFIG_VERSION) {
        return Err(Refused::Version);
    }
    // ALLOC: one entry each, bounded by the document read (MAX_DOC_BYTES).
    let mut out = Map::new();
    for (name, entry) in entries {
        if name == "_meta" {
            continue;
        }
        let cut = match kind {
            "internalusers" => user(&entry),
            "roles" => role(&entry),
            "rolesmapping" => keep(
                &entry,
                &["users", "backend_roles", "and_backend_roles", "hosts"],
            ),
            "actiongroups" => keep(&entry, &["allowed_actions", "type"]),
            "tenants" => Value::Object(Map::new()),
            "nodesdn" => keep(&entry, &["nodes_dn"]),
            "allowlist" => keep(&entry, &["enabled", "requests"]),
            "config" => config(&entry),
            _ => continue,
        };
        out.insert(name, cut);
    }
    Ok(out)
}

/// The fields of `entry` named in `names`, others left out.
fn keep(entry: &Value, names: &[&str]) -> Value {
    // ALLOC: the kept fields, within the entry read.
    let mut out = Map::new();
    for name in names {
        if let Some(value) = entry.get(*name) {
            out.insert((*name).to_owned(), value.clone());
        }
    }
    Value::Object(out)
}

/// A user: its roles and attributes, and its hash only when the evaluator
/// can verify it (bcrypt); without one the user cannot log in here.
fn user(entry: &Value) -> Value {
    let mut out = keep(
        entry,
        &["backend_roles", "opendistro_security_roles", "attributes"],
    );
    if let (Some(Value::String(hash)), Value::Object(fields)) = (entry.get("hash"), &mut out)
        && is_bcrypt(hash)
    {
        fields.insert("hash".to_owned(), Value::String(hash.clone()));
    }
    out
}

/// Whether `hash` is a bcrypt hash, the one kind the evaluator verifies.
fn is_bcrypt(hash: &str) -> bool {
    ["$2a$", "$2b$", "$2y$"].iter().any(|p| hash.starts_with(p))
}

/// A role: its permissions, document- and field-level security and masking
/// kept so the evaluator can refuse what it does not evaluate.
fn role(entry: &Value) -> Value {
    let mut out = keep(entry, &["cluster_permissions"]);
    let Value::Object(fields) = &mut out else {
        return out;
    };
    for (list, names) in [
        (
            "index_permissions",
            &[
                "index_patterns",
                "allowed_actions",
                "dls",
                "fls",
                "masked_fields",
            ][..],
        ),
        (
            "tenant_permissions",
            &["tenant_patterns", "allowed_actions"][..],
        ),
    ] {
        if let Some(Value::Array(items)) = entry.get(list) {
            // ALLOC: one permission each, within the entry read.
            let cut = items.iter().map(|item| keep(item, names)).collect();
            fields.insert(list.to_owned(), Value::Array(cut));
        }
    }
    out
}

/// The `config` entry: `dynamic`'s switches, the forwarded-for rules and each
/// domain's kinds, order and skipped users, with no authenticator or backend
/// settings except a JWT's claim rules and public key, so no password,
/// client secret or signing secret is copied.
fn config(entry: &Value) -> Value {
    let Some(dynamic) = entry.get("dynamic") else {
        return Value::Object(Map::new());
    };
    let mut kept = keep(
        dynamic,
        &[
            "do_not_fail_on_forbidden",
            "do_not_fail_on_forbidden_empty",
            "multi_rolespan_enabled",
            "filtered_alias_mode",
            "respect_request_indices_options",
            "hosts_resolver_mode",
        ],
    );
    let Value::Object(fields) = &mut kept else {
        return kept;
    };
    if let Some(http) = dynamic.get("http") {
        fields.insert(
            "http".to_owned(),
            keep(http, &["anonymous_auth_enabled", "xff"]),
        );
    }
    for (group, backend) in [
        ("authc", "authentication_backend"),
        ("authz", "authorization_backend"),
    ] {
        let Some(Value::Object(domains)) = dynamic.get(group) else {
            continue;
        };
        // ALLOC: one domain each, within the entry read.
        let mut cut = Map::new();
        for (name, domain) in domains {
            let mut d = keep(
                domain,
                &[
                    "http_enabled",
                    "transport_enabled",
                    "order",
                    "challenge",
                    "skip_users",
                ],
            );
            if let Value::Object(f) = &mut d {
                if let Some(b) = domain.get(backend) {
                    f.insert(backend.to_owned(), keep(b, &["type"]));
                }
                if let Some(a) = domain.get("http_authenticator") {
                    f.insert("http_authenticator".to_owned(), authenticator(a));
                }
            }
            cut.insert(name.clone(), d);
        }
        fields.insert(group.to_owned(), Value::Object(cut));
    }
    // ALLOC: one object, within the entry read.
    let mut out = Map::new();
    out.insert("dynamic".to_owned(), kept);
    Value::Object(out)
}

/// Whether `key` is one PEM public key and nothing else. A key in another
/// form (bare base64, which may be an HMAC secret) is left out, so that
/// domain fails closed.
fn is_public_pem(key: &str) -> bool {
    const BEGIN: &str = "-----BEGIN PUBLIC KEY-----";
    const END: &str = "-----END PUBLIC KEY-----";
    key.trim()
        .strip_prefix(BEGIN)
        .and_then(|rest| rest.strip_suffix(END))
        .is_some_and(|inner| {
            inner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/=\r\n ".contains(&b))
        })
}

/// An HTTP authenticator: its kind, and for a JWT the claims it reads and a
/// public key, never a shared secret.
fn authenticator(a: &Value) -> Value {
    let mut out = keep(a, &["type", "challenge"]);
    let jwt = a.get("type").and_then(Value::as_str) == Some("jwt");
    if let (true, Some(config), Value::Object(fields)) = (jwt, a.get("config"), &mut out) {
        let mut c = keep(
            config,
            &[
                "jwt_header",
                "jwt_url_parameter",
                "roles_key",
                "subject_key",
                "required_issuer",
                "required_audience",
                "jwt_clock_skew_tolerance_seconds",
            ],
        );
        let public = config
            .get("signing_key")
            .and_then(Value::as_str)
            .filter(|k| is_public_pem(k));
        if let (Some(key), Value::Object(cf)) = (public, &mut c) {
            cf.insert("signing_key".to_owned(), Value::String(key.to_owned()));
        }
        fields.insert("config".to_owned(), c);
    }
    out
}

#[cfg(test)]
#[path = "allow_tests.rs"]
mod tests;
