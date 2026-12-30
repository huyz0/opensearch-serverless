//! Publishing a read of the security documents: the body by conditional
//! create under a key never named before, then one conditional swap of the
//! pointer, kept monotonic by [`MirrorPointer::order`] (ADR 0218,
//! section 10).
//!
//! Requests: a changed config is one body PUT and one pointer PUT; an
//! unchanged one is one pointer PUT (the heartbeat); the pointer is GET only
//! when this process does not know its generation, or a swap lost. Retired
//! bodies are deleted by name, never listed.

use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::{BlobStore, CreateOutcome, SliceSource, SwapOutcome};
use oss_format::{
    MIRROR_MAX_POINTER_BYTES, MIRROR_MAX_RETIRED, MirrorOrder, MirrorPointer, mirror_body_key,
    mirror_body_matches,
};

use super::read::Read;

/// How often the designated member reads the stock cluster and swaps the
/// pointer's `checked_at`, in seconds.
pub(crate) const HEARTBEAT_SECONDS: u32 = 60;
/// How long a retired body stays, for a route node that read the pointer
/// just before the swap.
const RETIRED_KEEP_MILLIS: u64 = 15 * 60 * 1000;

/// How a publish ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Published {
    /// A new body is named.
    Changed,
    /// The same body, with a new `checked_at`.
    Heartbeat,
    /// The read was not newer than the pointer: nothing written, so the
    /// pointer ages out unless a newer read follows.
    NotNewer,
    /// Another writer swapped first: nothing of this read is left.
    Lost,
}

/// The mirror's keys under the stock base, and the pointer this process
/// last saw.
pub(crate) struct Publisher {
    store: Arc<dyn BlobStore>,
    pointer_key: String,
    body_prefix: String,
    known: Mutex<Option<(u64, Option<MirrorPointer>)>>,
}

impl Publisher {
    /// The mirror under `base` (the stock base, ending in `/` or empty).
    pub(crate) fn new(store: Arc<dyn BlobStore>, base: &str) -> Self {
        Self {
            store,
            // ALLOC: two keys, once.
            pointer_key: format!("{base}security-mirror/pointer"),
            body_prefix: format!("{base}security-mirror/body/"),
            known: Mutex::new(None),
        }
    }

    /// Publishes `read`, which began at `checked_at` (milliseconds), with
    /// `nonce` fresh for this call, at `now` (milliseconds).
    ///
    /// # Errors
    ///
    /// A request failed; what it changed is read back next time.
    pub(crate) fn publish(
        &self,
        read: &Read,
        checked_at: u64,
        now: u64,
        nonce: &str,
    ) -> Result<Published, String> {
        let (generation, current) = self.current()?;
        let mut next = MirrorPointer {
            body: String::new(),
            body_len: u64::try_from(read.body.len()).unwrap_or(u64::MAX),
            // ALLOC: two uuids a publish.
            cluster_uuid: read.cluster_uuid.clone(),
            index_uuid: read.index_uuid.clone(),
            state: read.state,
            docs: read.docs,
            checked_at_millis: checked_at,
            heartbeat_seconds: HEARTBEAT_SECONDS,
            retired: Vec::new(),
        };
        let order = current
            .as_ref()
            .map_or(MirrorOrder::Newer, |c| next.order(c));
        let same_body = current
            .as_ref()
            .filter(|c| mirror_body_matches(&c.body, &read.body));
        let (outcome, created) = match (order, same_body) {
            (MirrorOrder::NotNewer, _) => return Ok(Published::NotNewer),
            (MirrorOrder::Same | MirrorOrder::Newer, Some(c)) => {
                next.body.clone_from(&c.body);
                next.checked_at_millis = checked_at.max(c.checked_at_millis);
                (Published::Heartbeat, None)
            }
            // The same documents cut another way (another build's allow-list)
            // roll nothing back.
            (MirrorOrder::Newer | MirrorOrder::Same, None) => {
                next.body = mirror_body_key(&read.body, nonce);
                self.create_body(&next.body, &read.body)?;
                (Published::Changed, Some(next.body.clone()))
            }
        };
        let mut gone = Vec::new();
        if let Some(c) = &current {
            for (key, at) in &c.retired {
                if now.saturating_sub(*at) > RETIRED_KEEP_MILLIS {
                    // ALLOC: one key a retired body, at most MIRROR_MAX_RETIRED.
                    gone.push(key.clone());
                } else {
                    next.retired.push((key.clone(), *at));
                }
            }
            if c.body != next.body {
                next.retired.push((c.body.clone(), now));
            }
            while next.retired.len() > MIRROR_MAX_RETIRED {
                gone.push(next.retired.remove(0).0);
            }
        }
        let value = next.encode().ok_or("the pointer does not encode")?;
        match self
            .store
            .swap_register(&self.pointer_key, generation, &value)
        {
            Ok(SwapOutcome::Applied(generation)) => {
                *self.lock() = Some((generation, Some(next)));
                for key in gone {
                    // A body left behind costs storage only; the next delete retries nothing.
                    let _ = self.store.delete(&format!("{}{key}", self.body_prefix));
                }
                Ok(outcome)
            }
            Ok(_) => {
                *self.lock() = None;
                if let Some(key) = created {
                    let _ = self.store.delete(&format!("{}{key}", self.body_prefix));
                }
                Ok(Published::Lost)
            }
            Err(e) => {
                *self.lock() = None;
                Err(format!("the mirror pointer: {e}"))
            }
        }
    }

    /// The pointer's generation and value, read when not known.
    fn current(&self) -> Result<(u64, Option<MirrorPointer>), String> {
        if let Some(known) = self.lock().clone() {
            return Ok(known);
        }
        // ALLOC: one pointer, MIRROR_MAX_POINTER_BYTES and the register's framing.
        let mut buf = vec![0u8; MIRROR_MAX_POINTER_BYTES + 64];
        let read = self
            .store
            .read_register(&self.pointer_key, &mut buf)
            .map_err(|e| format!("the mirror pointer: {e}"))?;
        let known = match read {
            None => (ABSENT_GENERATION, None),
            Some(r) => {
                let parsed = buf.get(..r.len).and_then(MirrorPointer::parse);
                if parsed.is_none() {
                    // Replaced by the next read that swaps; bodies it named are left.
                    oss_obs::warn!(
                        "the security mirror pointer is not one this build reads",
                        key = self.pointer_key.as_str()
                    );
                }
                (r.generation, parsed)
            }
        };
        *self.lock() = Some(known.clone());
        Ok(known)
    }

    fn create_body(&self, key: &str, body: &[u8]) -> Result<(), String> {
        // ALLOC: one transfer buffer a changed config.
        let mut buf = vec![0u8; 64 << 10];
        let key = format!("{}{key}", self.body_prefix);
        match self
            .store
            .create_if_absent(&key, &mut SliceSource::new(body), &mut buf)
        {
            Ok(CreateOutcome::Created) => Ok(()),
            Ok(_) => Err(format!("the mirror body {key} was already there")),
            Err(e) => Err(format!("the mirror body {key}: {e}")),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<(u64, Option<MirrorPointer>)>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
#[path = "publish_tests.rs"]
mod tests;
