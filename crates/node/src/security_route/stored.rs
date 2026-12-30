//! `securityconfig` as stored configuration: what `GET` answers, and `PUT`
//! and `PATCH` when the cluster setting allows them
//! ([ADR 0170](../../../../docs/adr/0170-stored-security-config-and-persisted-security-settings.md)).

use oss_blob::BlobStore;
use oss_coordinator::security::{Answer, StoredConfig, access_denied, apply_ops, parse_ops};
use oss_doc::mapping::json::parse;
use oss_format::DocKind;
use oss_meta::{DocSet, MetaError};
use oss_rest::{Request, RestError};
use std::sync::Arc;

use super::{SecurityService, failure, who_of};
use crate::route_util::{read_body, refuse};
use crate::security_state::CONFIG_DOC;
use oss_coordinator::security::Kind;

/// The most a stored configuration or its patch may be.
const BODY_MESSAGE: &str = "a security configuration is larger than 64 KiB";

fn saved() -> Answer {
    Answer {
        status: 200,
        body: r#"{"status":"OK","message":"'config' updated."}"#.to_owned(),
    }
}

/// `config` with its `kibana` tenancy flags set to what the cluster settings
/// enforce, since those settings (not a stored document) switch tenancy.
fn tenancy_enforced(config: &str, view: crate::security_tenant::View) -> String {
    let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(config) else {
        return config.to_owned();
    };
    let kibana = &mut doc["config"]["dynamic"]["kibana"];
    if !kibana.is_object() {
        *kibana = serde_json::json!({});
    }
    kibana["multitenancy_enabled"] = view.enabled.into();
    kibana["private_tenant_enabled"] = (view.enabled && view.private).into();
    doc.to_string()
}

impl SecurityService {
    /// The `securityconfig` answer for the domains this node has.
    pub(super) fn securityconfig(&self) -> String {
        let config = match &self.openid {
            Some((rules, url)) => oss_coordinator::security::securityconfig_openid(rules, url),
            None => oss_coordinator::security::securityconfig(self.jwt.as_ref()),
        };
        let Some(l) = &self.ldap else { return config };
        let first = l.addresses.first();
        let host = first.map_or_else(String::new, |a| format!("{}:{}", a.host, a.port));
        oss_coordinator::security::securityconfig_ldap(
            &config,
            &oss_coordinator::security::LdapView {
                host: &host,
                tls: first.is_some_and(|a| a.tls || a.starttls),
                bind_dn: l.bind_dn.as_deref(),
                user_base: &l.user_base,
                user_search: &l.user_search,
                username_attribute: &l.username_attribute,
            },
        )
    }

    /// Stores `securityconfig` under `base` of `store`, so `PUT` and `PATCH`
    /// of it work when the cluster setting allows them.
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base that is not empty and does not end in `/`.
    pub fn with_stored_config(
        mut self,
        store: &Arc<dyn BlobStore>,
        base: &str,
    ) -> Result<Self, MetaError> {
        self.stored = Some(DocSet::new(
            Arc::clone(store),
            base,
            DocKind::SecuritySettings,
        )?);
        Ok(self)
    }

    /// Follows the cluster settings the routes read.
    #[must_use]
    pub fn with_runtime(mut self, runtime: Arc<crate::security_runtime::SecurityRuntime>) -> Self {
        self.runtime = Some(runtime);
        self
    }

    /// The refusal of a role's disabled endpoint (`endpoints_disabled`). The
    /// static administrator is never refused.
    pub(super) fn endpoint_disabled(
        &self,
        req: &Request<'_>,
        kind: Kind,
    ) -> Result<Option<Answer>, RestError> {
        let held = self.settings_held();
        let Some(state) = self.state.as_ref().filter(|_| !held.disabled.is_empty()) else {
            return Ok(None);
        };
        let config = state.config().map_err(|_| {
            refuse(
                503,
                "security_exception",
                "the security configuration is unavailable",
            )
        })?;
        let who = who_of(req);
        let roles = config.roles_of(who);
        Ok((!config.is_admin(who)
            && held.blocks(
                &roles,
                kind.segment(),
                &req.method().as_str().to_ascii_uppercase(),
            ))
        .then(oss_coordinator::security::access_denied))
    }

    /// The `400` of a password the cluster's password rule refuses.
    pub(super) fn password_rule(&self, password: &str) -> Option<Answer> {
        let reason = self.settings_held().password_refusal(password)?;
        // ALLOC: error path; one message.
        let mut text = String::new();
        oss_doc::mapping::json::write_str(&mut text, &reason);
        Some(Answer {
            status: 400,
            // ALLOC: error path; one message.
            body: format!(r#"{{"status":"error","reason":{text}}}"#),
        })
    }

    pub(super) fn settings_held(&self) -> Arc<crate::security_runtime::Held> {
        self.runtime
            .as_ref()
            .map_or_else(Default::default, |r| r.current())
    }

    /// What `GET securityconfig` answers: the node's domains with the stored
    /// configuration laid over them.
    ///
    /// # Errors
    ///
    /// `503` when the configuration snapshot cannot be had.
    pub(super) fn effective_config(&self) -> Result<String, RestError> {
        let base = self.securityconfig();
        let Some(state) = &self.state else {
            return Ok(base);
        };
        let view = state.tenancy();
        let config = state.config().map_err(|_| {
            refuse(
                503,
                "security_exception",
                "the security configuration is unavailable",
            )
        })?;
        Ok(tenancy_enforced(&config.stored().overlay(&base), view))
    }

    /// The refusal while changing `securityconfig` is not allowed: stock's
    /// 403, unless the cluster setting allows it and the node stores it.
    fn config_closed(&self) -> Option<Answer> {
        (self.stored.is_none() || !self.settings_held().allow_config_write).then(access_denied)
    }

    fn store_config(&self, config: &StoredConfig) -> Result<Answer, RestError> {
        let Some(set) = &self.stored else {
            return Ok(access_denied());
        };
        let Some(text) = config.to_stored() else {
            return Ok(access_denied());
        };
        self.buffer_for_write(|marker| {
            self.after_write_set(
                self.not_mirrored()
                    .and_then(|()| set.put(CONFIG_DOC, text.as_bytes(), false, marker)),
            )
        })?;
        Ok(saved())
    }

    /// `PUT securityconfig/config`.
    pub(super) fn put_config(&self, req: &mut Request<'_>) -> Result<Answer, RestError> {
        if let Some(closed) = self.config_closed() {
            return Ok(closed);
        }
        let body = read_body(
            req,
            oss_coordinator::security::MAX_CONFIG_BYTES,
            BODY_MESSAGE,
        )?;
        req.body().reserve(self.buffer_bytes)?;
        match StoredConfig::from_body(&body) {
            Ok(config) => self.store_config(&config),
            Err(answer) => Ok(answer),
        }
    }

    /// `PATCH securityconfig`: an RFC 6902 patch of the answer `GET` gives,
    /// checked as a `PUT` body is.
    pub(super) fn patch_config(&self, req: &mut Request<'_>) -> Result<Answer, RestError> {
        if let Some(closed) = self.config_closed() {
            return Ok(closed);
        }
        let body = read_body(
            req,
            oss_coordinator::security::MAX_CONFIG_BYTES,
            BODY_MESSAGE,
        )?;
        req.body().reserve(self.buffer_bytes)?;
        let ops = match parse_ops(&body) {
            Ok(ops) => ops,
            Err(answer) => return Ok(answer),
        };
        let current = self.effective_config()?;
        let Ok(doc) = parse(current.as_bytes()) else {
            return Err(refuse(500, "security_exception", "the answer is not JSON"));
        };
        let patched = match apply_ops(Some(doc), &ops) {
            Ok(Some(doc)) => doc,
            Ok(None) => return Ok(access_denied()),
            Err(answer) => return Ok(answer),
        };
        match StoredConfig::from_body(patched.to_json().as_bytes()) {
            Ok(config) => self.store_config(&config),
            Err(answer) => Ok(answer),
        }
    }

    fn buffer_for_write<T>(
        &self,
        run: impl FnOnce(&mut [u8]) -> Result<T, RestError>,
    ) -> Result<T, RestError> {
        // ALLOC: one marker buffer a request, buffer_bytes, reserved by the caller.
        let mut marker = vec![0u8; self.buffer_bytes];
        run(&mut marker)
    }

    fn after_write_set<T>(&self, result: Result<T, oss_meta::MetaError>) -> Result<T, RestError> {
        self.changed();
        result.map_err(|e| failure(&e))
    }
}
