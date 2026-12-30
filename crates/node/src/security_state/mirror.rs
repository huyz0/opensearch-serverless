//! A route node's read of the stock cluster's security config mirror
//! (ADR 0218, section 10): the pointer each refresh, the body only when it
//! names another, and a configuration built from it that fails closed on age,
//! on another stock cluster, and on every construct this evaluator does not
//! hold to the stock cluster's semantics.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::{BlobStore, ByteRange};
use oss_coordinator::security::{Config, Kind, StoredConfig};
use oss_doc::mapping::json::parse;
use oss_format::{MIRROR_MAX_POINTER_BYTES, MirrorPointer, mirror_body_matches};
use oss_mem::{MemoryBudget, Pool};
use serde_json::Value;

use crate::security_runtime::MirrorTrust;

/// What a node allows for clocks on top of `mirror_max_age`.
pub(crate) const SKEW_MILLIS: u64 = 30_000;

/// Why the mirror serves nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// `serverless.stock.base` is unset.
    NoBase,
    /// No pointer under the base.
    NoPointer,
    /// The pinned uuid is unset; the mirror names this one.
    NotPinned(String),
    /// The mirror names another stock cluster than the pinned one.
    OtherCluster(String),
    /// The last good read of the stock cluster is too old.
    Expired,
    /// The body is over `mirror_max_body_bytes`.
    TooLarge(u64),
    /// The stock cluster's allowlist is enabled, which is not evaluated here.
    Allowlist,
    /// A mirrored user has the static administrator's name.
    AdminShadowed,
    /// The stored `config` does not check here.
    Unsupported(String),
    /// The pointer or body could not be read or is not one.
    Unreadable(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoBase => write!(f, "[serverless.stock.base] is not set"),
            Self::NoPointer => write!(f, "no member of the stock cluster has written the mirror"),
            Self::NotPinned(uuid) => write!(
                f,
                "[serverless.security.stock_cluster_uuid] is not set; the mirror names stock cluster [{uuid}]"
            ),
            Self::OtherCluster(uuid) => write!(
                f,
                "the mirror names stock cluster [{uuid}], not [serverless.security.stock_cluster_uuid]"
            ),
            Self::Expired => write!(
                f,
                "the mirror's last read of the stock cluster is older than [serverless.security.mirror_max_age_seconds]"
            ),
            Self::TooLarge(len) => write!(
                f,
                "the mirror's body of {len} bytes is over [serverless.security.mirror_max_body_bytes]"
            ),
            Self::Allowlist => write!(
                f,
                "the stock cluster's allowlist is enabled, which is not evaluated here"
            ),
            Self::AdminShadowed => write!(
                f,
                "a user of the stock cluster has the static administrator's name"
            ),
            Self::Unsupported(why) => write!(
                f,
                "the stock cluster's security config is not evaluated here: {why}"
            ),
            Self::Unreadable(why) => write!(f, "the mirror cannot be read: {why}"),
        }
    }
}

/// How long a read of the pointer is used before the next request reads it again.
pub(crate) const READ_MILLIS: u64 = 10_000;

/// What a node last read.
struct Seen {
    trust: MirrorTrust,
    checked_at: u64,
    /// When the pointer was last read, on the monotonic clock.
    read_at: u64,
    /// When the read it names expires, on the monotonic clock.
    expires: u64,
    body_key: String,
    config: Arc<Config>,
}

/// The mirror as one node reads it.
pub(crate) struct MirrorSource {
    store: Arc<dyn BlobStore>,
    budget: MemoryBudget,
    seen: Mutex<Option<Seen>>,
    /// Held while the store is read: one read at a time.
    reading: Mutex<()>,
}

/// The static administrator and the roles that open the management API.
pub(crate) struct Local<'a> {
    pub admin: (&'a str, &'a str),
    pub admin_roles: Option<Vec<String>>,
}

impl MirrorSource {
    pub(crate) fn new(store: Arc<dyn BlobStore>, budget: MemoryBudget) -> Self {
        Self {
            store,
            budget,
            seen: Mutex::new(None),
            reading: Mutex::new(()),
        }
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Option<Seen>> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What was read, while it is fresh under `trust` and not expired at `mono`.
    fn held(&self, trust: &MirrorTrust, mono: u64, within: u64) -> Option<Arc<Config>> {
        self.seen()
            .as_ref()
            .filter(|s| {
                s.trust == *trust
                    && mono < s.expires
                    && mono.checked_sub(s.read_at).is_some_and(|a| a < within)
            })
            .map(|s| Arc::clone(&s.config))
    }

    /// The configuration the mirror under `trust` holds. The pointer is read
    /// when the last read is older than [`READ_MILLIS`]; while another
    /// request reads, or when a read fails without refusing, the last read
    /// serves until it expires and never after. `wall` is milliseconds since
    /// the epoch, `mono` the caller's monotonic clock.
    ///
    /// # Errors
    ///
    /// As [`Refusal`] says; nothing is served on any of them.
    pub(crate) fn config(
        &self,
        trust: &MirrorTrust,
        local: &Local<'_>,
        (wall, mono): (u64, u64),
    ) -> Result<Arc<Config>, Refusal> {
        if let Some(config) = self.held(trust, mono, READ_MILLIS) {
            return Ok(config);
        }
        let _reading = match self.reading.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                if let Some(config) = self.held(trust, mono, u64::MAX) {
                    return Ok(config);
                }
                self.reading.lock().unwrap_or_else(PoisonError::into_inner)
            }
        };
        if let Some(config) = self.held(trust, mono, READ_MILLIS) {
            return Ok(config);
        }
        match self.read(trust, local, (wall, mono)) {
            Ok(config) => Ok(config),
            Err(Refusal::Unreadable(why)) => {
                oss_obs::warn!(
                    "the security config mirror cannot be read",
                    reason = why.as_str()
                );
                self.held(trust, mono, u64::MAX)
                    .ok_or(Refusal::Unreadable(why))
            }
            Err(refused) => {
                *self.seen() = None;
                Err(refused)
            }
        }
    }

    fn read(
        &self,
        trust: &MirrorTrust,
        local: &Local<'_>,
        (wall, mono): (u64, u64),
    ) -> Result<Arc<Config>, Refusal> {
        if trust.base.is_empty() {
            return Err(Refusal::NoBase);
        }
        let pointer = self.pointer(&trust.base)?;
        if trust.cluster_uuid.is_empty() {
            return Err(Refusal::NotPinned(pointer.cluster_uuid));
        }
        if pointer.cluster_uuid != trust.cluster_uuid {
            return Err(Refusal::OtherCluster(pointer.cluster_uuid));
        }
        let known = self.seen().as_ref().filter(|s| s.trust == *trust).map(|s| {
            (
                s.checked_at,
                s.expires,
                s.body_key.clone(),
                Arc::clone(&s.config),
            )
        });
        let expires = match &known {
            Some((checked_at, expires, ..)) if *checked_at == pointer.checked_at_millis => *expires,
            // A checked_at ahead of this clock counts as now.
            _ => {
                let checked = pointer.checked_at_millis.min(wall);
                let deadline = checked
                    .saturating_add(trust.max_age_millis)
                    .saturating_add(SKEW_MILLIS);
                mono.saturating_add(deadline.saturating_sub(wall))
            }
        };
        if mono >= expires {
            *self.seen() = None;
            return Err(Refusal::Expired);
        }
        let config = match known {
            Some((_, _, key, config)) if key == pointer.body => config,
            _ => Arc::new(self.body(trust, &pointer, local)?),
        };
        *self.seen() = Some(Seen {
            // ALLOC: the trust's two short strings, a changed pointer.
            trust: trust.clone(),
            checked_at: pointer.checked_at_millis,
            read_at: mono,
            expires,
            body_key: pointer.body,
            config: Arc::clone(&config),
        });
        Ok(config)
    }

    fn pointer(&self, base: &str) -> Result<MirrorPointer, Refusal> {
        // ALLOC: one pointer and the register's framing, a refresh.
        let mut buf = vec![0u8; MIRROR_MAX_POINTER_BYTES + 64];
        let key = format!("{base}security-mirror/pointer");
        let read = self
            .store
            .read_register(&key, &mut buf)
            .map_err(|e| Refusal::Unreadable(e.to_string()))?
            .ok_or(Refusal::NoPointer)?;
        buf.get(..read.len)
            .and_then(MirrorPointer::parse)
            .ok_or_else(|| {
                Refusal::Unreadable("the pointer is not one this build reads".to_owned())
            })
    }

    fn body(
        &self,
        trust: &MirrorTrust,
        pointer: &MirrorPointer,
        local: &Local<'_>,
    ) -> Result<Config, Refusal> {
        if pointer.body_len > u64::try_from(trust.max_body).unwrap_or(u64::MAX) {
            return Err(Refusal::TooLarge(pointer.body_len));
        }
        let key = format!("{}security-mirror/body/{}", trust.base, pointer.body);
        let _reserved = self
            .budget
            .try_reserve(Pool::RequestBodies, trust.max_body)
            .map_err(|e| Refusal::Unreadable(format!("security mirror memory: {e}")))?;
        // ALLOC: the body, at most mirror_max_body_bytes, reserved above.
        let mut body = Vec::with_capacity(usize::try_from(pointer.body_len).unwrap_or(0));
        let limit = trust.max_body;
        let mut sink = |chunk: &[u8]| {
            if body.len().saturating_add(chunk.len()) > limit {
                return Err(oss_blob::BlobError::InvalidArgument(
                    "the mirror body is over its cap",
                ));
            }
            body.extend_from_slice(chunk);
            Ok(())
        };
        let mut buf = [0u8; 64 << 10];
        self.store
            .get(&key, ByteRange::Full, &mut buf, &mut sink)
            .map_err(|e| Refusal::Unreadable(format!("{key}: {e}")))?;
        if !mirror_body_matches(&pointer.body, &body) {
            return Err(Refusal::Unreadable(format!(
                "{key} does not match its hash"
            )));
        }
        let body: Value =
            serde_json::from_slice(&body).map_err(|e| Refusal::Unreadable(e.to_string()))?;
        translate(&body, local)
    }
}

/// The configuration a mirror body holds, failing closed: a role with
/// document- or field-level security or masking takes every role from its
/// holders; `hosts` in a mapping grants nothing (it is not read); anonymous
/// access and `do_not_fail_on_forbidden` are off; an enabled allowlist and a
/// user named as the static administrator refuse it all.
pub(crate) fn translate(body: &Value, local: &Local<'_>) -> Result<Config, Refusal> {
    let admin = local.admin;
    let allowlist_on = body
        .pointer("/allowlist/config/enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if allowlist_on {
        return Err(Refusal::Allowlist);
    }
    let mut config = Config::new().with_admin(admin.0, admin.1);
    // ALLOC: one name a filtering role, bounded by the body.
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
    if let Some(stored) = body.pointer("/config/config") {
        let mut stored = stored.clone();
        if let Some(dynamic) = stored.get_mut("dynamic").and_then(Value::as_object_mut) {
            dynamic.insert("do_not_fail_on_forbidden".to_owned(), Value::Bool(false));
            if let Some(http) = dynamic.get_mut("http").and_then(Value::as_object_mut) {
                http.insert("anonymous_auth_enabled".to_owned(), Value::Bool(false));
            }
        }
        // ALLOC: the config entry's text, bounded by the body.
        let text = serde_json::json!({ "config": stored }).to_string();
        let stored = StoredConfig::from_body(text.as_bytes())
            .map_err(|answer| Refusal::Unsupported(answer.body))?;
        config = config.with_stored(stored);
    }
    Ok(config
        .with_refused_roles(refused)
        .with_admin_roles(local.admin_roles.clone()))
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

#[cfg(test)]
mod tests;
