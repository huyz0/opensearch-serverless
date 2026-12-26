//! Whether the index a shard belongs to is still the one it was opened
//! for: a delete and a recreate keep the name and change the uuid, and a
//! writer must not go on serving the deleted one.
//!
//! The Java's `ensureIncarnationLive`: one descriptor read, and within
//! the fence window after it, none.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_meta::DescriptorStore;

/// How long a confirmed incarnation is trusted: the Java's
/// `INCARNATION_FENCE_MILLIS`.
pub const FENCE_WINDOW: Duration = Duration::from_secs(1);

/// What a writer asks before it writes: is this uuid the live one?
pub trait Incarnation: Send + Sync {
    /// Whether index `name` is currently the incarnation `uuid`.
    ///
    /// # Errors
    ///
    /// The descriptor could not be read.
    fn live(&self, name: &str, uuid: &str) -> Result<bool, String>;
}

/// [`Incarnation`] over the descriptor register: one read.
pub struct DescriptorIncarnation {
    descriptors: Arc<DescriptorStore>,
}

impl DescriptorIncarnation {
    /// The check over `descriptors`.
    pub fn new(descriptors: Arc<DescriptorStore>) -> Self {
        Self { descriptors }
    }
}

impl Incarnation for DescriptorIncarnation {
    fn live(&self, name: &str, uuid: &str) -> Result<bool, String> {
        // ALLOC: one descriptor's bytes a read.
        let mut buf = vec![0u8; 64 << 10];
        let record = self
            .descriptors
            .get(name, &mut buf)
            .map_err(|e| e.to_string())?;
        Ok(record.is_some_and(|r| r.uuid == uuid))
    }
}

/// An [`Incarnation`] remembered for a fence window.
pub(super) struct Fenced {
    check: Arc<dyn Incarnation>,
    window: Duration,
    confirmed: Mutex<Confirmations>,
}

#[derive(Default)]
struct Confirmations {
    recent: Vec<(Arc<str>, Instant)>,
    pending: Vec<Arc<str>>,
}

impl Fenced {
    pub(super) fn new(check: Arc<dyn Incarnation>, window: Duration) -> Self {
        Self {
            check,
            window,
            // ALLOC: one entry an index confirmed.
            confirmed: Mutex::default(),
        }
    }

    /// Confirms the incarnation, reading only outside the window.
    pub(super) fn ensure(&self, name: &str, uuid: &str) -> Result<bool, String> {
        let pending = {
            let mut state = super::lock(&self.confirmed);
            if state
                .recent
                .iter()
                .any(|(u, at)| u.as_ref() == uuid && at.elapsed() < self.window)
            {
                return Ok(true);
            }
            // ALLOC: one UUID per in-flight descriptor check, reused on success.
            let id: Arc<str> = Arc::from(uuid);
            state.pending.push(id.clone());
            id
        };
        let answer = self.check.live(name, uuid);
        let mut state = super::lock(&self.confirmed);
        // A successful local deletion invalidates even an unfinished read.
        let Some(pos) = state
            .pending
            .iter()
            .position(|id| Arc::ptr_eq(id, &pending))
        else {
            return Ok(false);
        };
        state.pending.swap_remove(pos);
        let live = answer?;
        let confirmed = &mut state.recent;
        let window = self.window;
        // Entries past the window are dropped here, so the list holds only
        // the indexes written within the last window.
        confirmed.retain(|(u, at)| u.as_ref() != uuid && at.elapsed() < window);
        if live {
            // ALLOC: one entry an index confirmed.
            confirmed.push((pending, Instant::now()));
        }
        Ok(live)
    }

    fn invalidate(&self, uuid: &str) {
        let mut state = super::lock(&self.confirmed);
        state.recent.retain(|(id, _)| id.as_ref() != uuid);
        state.pending.retain(|id| id.as_ref() != uuid);
    }
}

impl super::WriterRole {
    // A local delete has stronger evidence than either confirmation window.
    pub(crate) fn deleted_index(&self, index: &str, uuid: &str, shards: u32) {
        let Some(cache) = self.names.live_cache.get() else {
            return;
        };
        if let Some(cache) = cache {
            cache.invalidate(index);
        }
        if let Some(fence) = &self.incarnation {
            fence.invalidate(uuid);
        }
        for shard in 0..shards {
            self.deleted_shard(uuid, shard);
        }
    }

    /// Lets go of shard `shard` of the deleted index `uuid` without
    /// publishing it: its pipeline fails, its slot is released once idle,
    /// and nothing of it is kept asleep or prepared. A stock member calls
    /// it for each copy of an index the cluster state deleted.
    pub(crate) fn deleted_shard(&self, uuid: &str, shard: u32) {
        if let Some(slot) = self.slot(uuid, shard) {
            let mut held = super::lock(&slot);
            let pipe = held.pipeline();
            pipe.fail();
            if !pipe.busy() {
                held.release();
                drop(held);
                self.release(uuid, shard, &slot);
            }
        }
        self.take_asleep(uuid, shard);
        self.forget_prepared(uuid, shard);
    }
}

#[cfg(test)]
#[test]
fn deletion_discards_a_positive_confirmation_still_in_flight() {
    use std::sync::Barrier;
    struct Delayed(Barrier);
    impl Incarnation for Delayed {
        fn live(&self, _: &str, _: &str) -> Result<bool, String> {
            self.0.wait();
            self.0.wait();
            Ok(true)
        }
    }
    let check = Arc::new(Delayed(Barrier::new(2)));
    let fence = Fenced::new(check.clone(), Duration::from_secs(60));
    std::thread::scope(|scope| {
        let read = scope.spawn(|| fence.ensure("logs", "old"));
        check.0.wait();
        fence.invalidate("old");
        check.0.wait();
        assert_eq!(read.join().unwrap(), Ok(false));
    });
    let state = super::lock(&fence.confirmed);
    assert!(state.recent.is_empty() && state.pending.is_empty());
}
