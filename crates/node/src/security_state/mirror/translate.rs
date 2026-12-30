//! The configuration a mirror body holds, failing closed wherever this
//! evaluator would not hold the stock cluster's meaning.

use std::collections::BTreeSet;

use oss_coordinator::security::{Config, Kind, StoredConfig};
use oss_doc::mapping::json::parse;
use serde_json::{Map, Value};

use super::Refusal;

/// The static administrator and the roles that open the management API.
pub(crate) struct Local<'a> {
    pub(crate) admin: (&'a str, &'a str),
    pub(crate) admin_roles: Option<&'a [String]>,
}

/// The configuration `body` holds:
/// - a role with `dls`, `fls` or `masked_fields` takes every role from whoever
///   holds it, since in the stock cluster a role without them does not lift
///   them (`plugins.security.dfm_empty_overrides_all` is false by default);
/// - a mapping's `hosts` grants nothing (it is not read);
/// - `http.anonymous_auth_enabled` and `do_not_fail_on_forbidden` are off;
/// - a domain with `http_enabled: false` is left out, as the stock cluster
///   leaves it out of REST authentication;
/// - an allowlist not plainly disabled, `multi_rolespan_enabled: false`, a user
///   with the static administrator's name, no `config`, or one that does not
///   check here refuses it all.
///
/// # Errors
///
/// [`Refusal::Allowlist`], [`Refusal::AdminShadowed`], [`Refusal::Unsupported`].
pub(crate) fn translate(body: &Value, local: &Local<'_>) -> Result<Config, Refusal> {
    let admin = local.admin;
    match body.pointer("/allowlist/config/enabled") {
        None | Some(Value::Bool(false)) => {}
        Some(_) => return Err(Refusal::Allowlist),
    }
    let mut config = Config::new().with_admin(admin.0, admin.1);
    // ALLOC: one name a filtering role, bounded by the body (reserved by the caller).
    let mut refused = BTreeSet::new();
    for (field, kind) in [
        ("internalusers", Kind::InternalUsers),
        ("roles", Kind::Roles),
        ("rolesmapping", Kind::RolesMapping),
        ("actiongroups", Kind::ActionGroups),
        ("tenants", Kind::Tenants),
    ] {
        let Some(Value::Object(entries)) = body.get(field) else {
            continue;
        };
        for (name, entry) in entries {
            if kind == Kind::InternalUsers && name == admin.0 {
                return Err(Refusal::AdminShadowed);
            }
            if kind == Kind::Roles && filters(entry) {
                // ALLOC: as above.
                refused.insert(name.clone());
                continue;
            }
            // ALLOC: one entry's text, bounded by the body.
            let text = entry.to_string();
            if let Ok(json) = parse(text.as_bytes()) {
                config.add(kind, name, &json);
            }
        }
    }
    let Some(Value::Object(stored)) = body.pointer("/config/config") else {
        return Err(Refusal::Unsupported(
            "the mirror holds no `config`".to_owned(),
        ));
    };
    let mut stored = stored.clone();
    let Some(Value::Object(dynamic)) = stored.get_mut("dynamic") else {
        return Err(Refusal::Unsupported(
            "`config` holds no `dynamic`".to_owned(),
        ));
    };
    if dynamic.get("multi_rolespan_enabled") == Some(&Value::Bool(false)) {
        return Err(Refusal::Unsupported(
            "`multi_rolespan_enabled` is false".to_owned(),
        ));
    }
    dynamic.insert("do_not_fail_on_forbidden".to_owned(), Value::Bool(false));
    if let Some(Value::Object(http)) = dynamic.get_mut("http") {
        http.insert("anonymous_auth_enabled".to_owned(), Value::Bool(false));
    }
    for section in ["authc", "authz"] {
        if let Some(Value::Object(domains)) = dynamic.get_mut(section) {
            domains.retain(|_, d| d.get("http_enabled") != Some(&Value::Bool(false)));
        }
    }
    // ALLOC: the config entry's text, bounded by the body.
    let text = Value::Object(Map::from_iter([(
        "config".to_owned(),
        Value::Object(stored),
    )]))
    .to_string();
    let stored = StoredConfig::from_body(text.as_bytes())
        .map_err(|answer| Refusal::Unsupported(answer.body))?;
    Ok(config
        .with_stored(stored)
        .with_refused_roles(refused)
        .with_admin_roles(local.admin_roles.map(<[String]>::to_vec)))
}

/// Whether any of a role's index permissions filters documents or fields.
fn filters(role: &Value) -> bool {
    role.get("index_permissions")
        .and_then(Value::as_array)
        .is_some_and(|ps| {
            ps.iter().any(|p| {
                let set = |k: &str| match p.get(k) {
                    None | Some(Value::Null) => false,
                    Some(Value::String(s)) => !s.is_empty(),
                    Some(Value::Array(a)) => !a.is_empty(),
                    Some(_) => true,
                };
                set("dls") || set("fls") || set("masked_fields")
            })
        })
}
