//! A route node's read of the stock cluster's security config mirror
//! (ADR 0218, section 10): the pointer at most every [`READ_MILLIS`] while
//! requests come, the body only when the pointer names another, and a
//! configuration built from it that fails closed on age, on another stock
//! cluster, and on every construct this evaluator does not hold to the stock
//! cluster's semantics ([`translate()`]).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};

use oss_blob::{BlobError, BlobStore, ByteRange};
use oss_coordinator::security::Config;
use oss_format::{MIRROR_MAX_POINTER_BYTES, MirrorPointer, mirror_body_matches};
use oss_mem::{MemoryBudget, Pool, Reservation};

use crate::security_runtime::MirrorTrust;

mod translate;

pub(crate) use translate::{Local, translate};

/// What a node allows for clocks on top of `mirror_max_age`.
pub(crate) const SKEW_MILLIS: u64 = 30_000;

/// How long one read of the pointer, or one refusal, is used.
pub(crate) const READ_MILLIS: u64 = 10_000;

/// How many times a body's length is reserved while its configuration is held:
/// the parsed tree and the configuration built from it.
const HELD_FACTOR: usize = 8;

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
    /// The pointer's `checked_at` is ahead of this node's clock by more than the allowance.
    Future(u64),
    /// The body is over `mirror_max_body_bytes`.
    TooLarge(u64),
    /// The stock cluster's allowlist is enabled, which is not evaluated here.
    Allowlist,
    /// A mirrored user has the static administrator's name.
    AdminShadowed,
    /// Something the body holds is not evaluated here as the stock cluster would.
    Unsupported(String),
    /// The pointer or body is not one: unparsable, or not matching its hash.
    Corrupt(String),
    /// The store failed; the last good read serves until it expires.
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
            Self::Future(at) => write!(
                f,
                "the mirror was checked at [{at}], ahead of this node's clock"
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
            Self::Corrupt(why) => write!(f, "the mirror is not one this node reads: {why}"),
            Self::Unreadable(why) => write!(f, "the mirror cannot be read: {why}"),
        }
    }
}

/// A body read and evaluated, held while the pointer names it.
struct Served {
    /// When the read it names expires, on the monotonic clock.
    expires: u64,
    body_key: String,
    config: Arc<Config>,
    _reserved: Reservation,
}

/// What a node last read under one trust.
struct Seen {
    trust: MirrorTrust,
    /// When the pointer was last read, on the monotonic clock.
    read_at: u64,
    /// The last body served, kept through a failed read until it expires.
    served: Option<Served>,
    /// The last refusal, with the body it refused when it was the body's.
    refused: Option<(Refusal, Option<String>)>,
    /// The last pointer's `checked_at` and the deadline first computed for
    /// it: never moved later, whatever this node's wall clock does.
    deadline: Option<(u64, u64)>,
}

impl Seen {
    /// What a request is answered from it at `mono`.
    fn answer(&self, mono: u64) -> Result<Arc<Config>, Refusal> {
        match (&self.refused, &self.served) {
            (None | Some((Refusal::Unreadable(_), _)), Some(s)) if mono < s.expires => {
                Ok(Arc::clone(&s.config))
            }
            (None, Some(_)) => Err(Refusal::Expired),
            (Some((r, _)), _) => Err(r.clone()),
            (None, None) => Err(Refusal::NoPointer),
        }
    }
}

/// The mirror as one node reads it.
pub(crate) struct MirrorSource {
    store: Arc<dyn BlobStore>,
    budget: MemoryBudget,
    seen: Mutex<Option<Seen>>,
    /// Held while the store is read: one read at a time.
    reading: Mutex<()>,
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

    fn seen(&self) -> MutexGuard<'_, Option<Seen>> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The answer from the last read under `trust` when it is younger than `within`.
    fn held(
        &self,
        trust: &MirrorTrust,
        mono: u64,
        within: u64,
    ) -> Option<Result<Arc<Config>, Refusal>> {
        self.seen()
            .as_ref()
            .filter(|s| s.trust == *trust && mono.saturating_sub(s.read_at) < within)
            .map(|s| s.answer(mono))
    }

    /// The configuration the mirror under `trust` holds. The pointer is read
    /// when the last read, or refusal, is older than [`READ_MILLIS`]; while
    /// another request reads, or after the store fails, the last body read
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
        if let Some(answer) = self.held(trust, mono, READ_MILLIS) {
            return answer;
        }
        let _reading = match self.reading.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => {
                // Another request reads: whatever was last read answers, a
                // refusal too, so no request waits on the store behind it.
                if let Some(answer) = self.held(trust, mono, u64::MAX) {
                    return answer;
                }
                self.reading.lock().unwrap_or_else(PoisonError::into_inner)
            }
        };
        if let Some(answer) = self.held(trust, mono, READ_MILLIS) {
            return answer;
        }
        let outcome = self.read(trust, local, (wall, mono));
        let mut seen = self.seen();
        let mut next = match seen.take() {
            Some(s) if s.trust == *trust => s,
            // ALLOC: the trust's two short strings, when it changed.
            _ => Seen {
                trust: trust.clone(),
                read_at: mono,
                served: None,
                refused: None,
                deadline: None,
            },
        };
        next.read_at = mono;
        let before = next.refused.as_ref().map(|(r, _)| r.clone());
        match outcome {
            Ok(served) => {
                next.served = Some(served);
                next.refused = None;
            }
            Err((refusal, body)) => {
                if !matches!(refusal, Refusal::Unreadable(_)) {
                    next.served = None;
                }
                next.refused = Some((refusal, body));
            }
        }
        let after = next.refused.as_ref().map(|(r, _)| r);
        let kind = |r: Option<&Refusal>| r.map(std::mem::discriminant);
        if let Some(refused) = after
            && kind(after) != kind(before.as_ref())
        {
            let reason = refused.to_string();
            if next.served.is_some() {
                oss_obs::warn!(
                    "the security config mirror cannot be read; the last read serves until it expires",
                    reason = reason.as_str()
                );
            } else {
                oss_obs::warn!(
                    "the security config mirror is refused",
                    reason = reason.as_str()
                );
            }
        }
        let answer = next.answer(mono);
        *seen = Some(next);
        answer
    }

    /// One read of the pointer, and of the body when it names another than
    /// the one held or last refused.
    fn read(
        &self,
        trust: &MirrorTrust,
        local: &Local<'_>,
        (wall, mono): (u64, u64),
    ) -> Result<Served, (Refusal, Option<String>)> {
        if trust.base.is_empty() {
            return Err((Refusal::NoBase, None));
        }
        let pointer = self.pointer(&trust.base).map_err(|r| (r, None))?;
        if trust.cluster_uuid.is_empty() {
            return Err((Refusal::NotPinned(pointer.cluster_uuid), None));
        }
        if pointer.cluster_uuid != trust.cluster_uuid {
            return Err((Refusal::OtherCluster(pointer.cluster_uuid), None));
        }
        if pointer.checked_at_millis > wall.saturating_add(SKEW_MILLIS) {
            return Err((Refusal::Future(pointer.checked_at_millis), None));
        }
        // From checked_at itself, so a pointer nobody moves is never re-armed.
        let deadline = pointer
            .checked_at_millis
            .saturating_add(trust.max_age_millis)
            .saturating_add(SKEW_MILLIS);
        let left = deadline.saturating_sub(wall);
        let mut expires = mono.saturating_add(left);
        let mut seen = self.seen();
        if seen.as_ref().is_none_or(|s| s.trust != *trust) {
            // ALLOC: the trust's two short strings, when it changed.
            *seen = Some(Seen {
                trust: trust.clone(),
                read_at: mono,
                served: None,
                refused: None,
                deadline: None,
            });
        }
        let known = seen.as_mut().filter(|s| s.trust == *trust);
        if let Some(s) = known {
            match s.deadline {
                Some((at, first)) if at == pointer.checked_at_millis => {
                    expires = expires.min(first)
                }
                _ => s.deadline = Some((pointer.checked_at_millis, expires)),
            }
        }
        if mono >= expires {
            return Err((Refusal::Expired, None));
        }
        let known = seen.as_mut().filter(|s| s.trust == *trust);
        if let Some(s) = known {
            if let Some((refused, Some(key))) = &s.refused
                && *key == pointer.body
                && !matches!(refused, Refusal::Unreadable(_))
            {
                return Err((refused.clone(), Some(pointer.body)));
            }
            if let Some(held) = s.served.take_if(|h| h.body_key == pointer.body) {
                return Ok(Served { expires, ..held });
            }
        }
        drop(seen);
        let (config, reserved) = self
            .body(trust, &pointer, local)
            .map_err(|r| (r, Some(pointer.body.clone())))?;
        Ok(Served {
            expires,
            body_key: pointer.body,
            config: Arc::new(config),
            _reserved: reserved,
        })
    }

    fn pointer(&self, base: &str) -> Result<MirrorPointer, Refusal> {
        // ALLOC: one pointer and the register's framing, a read every READ_MILLIS at most.
        let mut buf = vec![0u8; MIRROR_MAX_POINTER_BYTES + 64];
        // ALLOC: one key, as above.
        let key = format!("{base}security-mirror/pointer");
        let read = self
            .store
            .read_register(&key, &mut buf)
            .map_err(|e| Refusal::Unreadable(e.to_string()))?
            .ok_or(Refusal::NoPointer)?;
        buf.get(..read.len)
            .and_then(MirrorPointer::parse)
            .ok_or_else(|| Refusal::Corrupt(format!("{key} is not a pointer this build reads")))
    }

    fn body(
        &self,
        trust: &MirrorTrust,
        pointer: &MirrorPointer,
        local: &Local<'_>,
    ) -> Result<(Config, Reservation), Refusal> {
        let len = usize::try_from(pointer.body_len).unwrap_or(usize::MAX);
        if len > trust.max_body {
            return Err(Refusal::TooLarge(pointer.body_len));
        }
        // ALLOC: one key, a changed body.
        let key = format!("{}security-mirror/body/{}", trust.base, pointer.body);
        let reserved = self
            .budget
            .try_reserve(Pool::RequestBodies, len.saturating_mul(HELD_FACTOR))
            .map_err(|e| Refusal::Unreadable(format!("security mirror memory: {e}")))?;
        // ALLOC: the body, its length from the pointer, reserved above.
        let mut body = Vec::with_capacity(len);
        let mut sink = |chunk: &[u8]| {
            if body.len().saturating_add(chunk.len()) > len {
                return Err(BlobError::InvalidArgument(
                    "the mirror body is longer than its pointer says",
                ));
            }
            body.extend_from_slice(chunk);
            Ok(())
        };
        // ALLOC: one read buffer, a changed body.
        let mut buf = vec![0u8; 64 << 10];
        self.store
            .get(&key, ByteRange::Full, &mut buf, &mut sink)
            .map_err(|e| match e {
                BlobError::InvalidArgument(why) => Refusal::Corrupt(format!("{key}: {why}")),
                other => Refusal::Unreadable(format!("{key}: {other}")),
            })?;
        if !mirror_body_matches(&pointer.body, &body) {
            return Err(Refusal::Corrupt(format!("{key} does not match its hash")));
        }
        drop(buf);
        let parsed = serde_json::from_slice(&body).map_err(|e| Refusal::Corrupt(e.to_string()));
        drop(body);
        let body: serde_json::Value = parsed?;
        Ok((translate(&body, local)?, reserved))
    }
}

#[cfg(test)]
mod tests;
