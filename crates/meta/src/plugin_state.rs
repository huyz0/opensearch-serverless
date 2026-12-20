//! The register store plugin registers go through: the schedule registries,
//! their claims and counters, the jobs plugins schedule, a tenant's monitor
//! index and each monitor's alerts. Callers hold a
//! blob store for content and announcements; their
//! registers go through the state store installed for that blob store, so
//! a node chooses where plugin registers live, and counts them, in one
//! place. A blob store with none installed (every test, a tool) gets its
//! own registers, one call to one call, as before.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use oss_blob::BlobStore;
use oss_blob::state::{BlobState, StateStore};

/// One installed state store and the blob store it answers for.
struct Entry {
    id: u64,
    blob: Weak<dyn BlobStore>,
    state: Arc<dyn StateStore>,
}

// ALLOC: grows by one entry a node in the process, at its start.
static INSTALLED: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn installed() -> std::sync::MutexGuard<'static, Vec<Entry>> {
    INSTALLED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Removes its state store when dropped.
#[must_use = "the state store is removed when this is dropped"]
pub struct PluginStateGuard {
    id: u64,
}

impl Drop for PluginStateGuard {
    fn drop(&mut self) {
        installed().retain(|e| e.id != self.id);
    }
}

/// Sends the plugin registers of `blob` through `state` until the guard
/// drops. Install before anything builds a registry over `blob`: a registry
/// looks its state store up once, when built. While one install for `blob`
/// lives, a later one for the same store is not used (several nodes in one
/// process sharing a store share the first node's state store). The table
/// holds `blob` weakly, so an entry never answers for a new store at a
/// freed address.
pub fn install_plugin_state(
    blob: &Arc<dyn BlobStore>,
    state: Arc<dyn StateStore>,
) -> PluginStateGuard {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    // ALLOC: one entry a node, at its start.
    installed().push(Entry {
        id,
        blob: Arc::downgrade(blob),
        state,
    });
    PluginStateGuard { id }
}

/// The state store the plugin registers of `blob` go through: the first
/// one installed for this very store (the same allocation, not a wrapper
/// of it), else `blob`'s own registers.
#[must_use]
pub fn plugin_state(blob: &Arc<dyn BlobStore>) -> Arc<dyn StateStore> {
    let found = installed()
        .iter()
        .find(|e| {
            e.blob.strong_count() > 0 && std::ptr::addr_eq(e.blob.as_ptr(), Arc::as_ptr(blob))
        })
        .map(|e| Arc::clone(&e.state));
    // ALLOC: one adapter, only for a store with none installed.
    found.unwrap_or_else(|| Arc::new(BlobState::new(Arc::clone(blob))))
}

#[cfg(test)]
mod tests {
    use oss_blob::Emulator;
    use oss_blob::state::MemState;

    use super::*;

    fn emulator() -> Arc<dyn BlobStore> {
        Arc::new(Emulator::new(1 << 20, 1))
    }

    #[test]
    fn a_store_gets_the_state_installed_for_it_and_only_while_installed() {
        let blob = emulator();
        let other = emulator();
        let mem: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
        let guard = install_plugin_state(&blob, Arc::clone(&mem));
        assert!(std::ptr::addr_eq(
            Arc::as_ptr(&plugin_state(&blob)),
            Arc::as_ptr(&mem)
        ));
        assert!(!std::ptr::addr_eq(
            Arc::as_ptr(&plugin_state(&other)),
            Arc::as_ptr(&mem)
        ));
        drop(guard);
        assert!(!std::ptr::addr_eq(
            Arc::as_ptr(&plugin_state(&blob)),
            Arc::as_ptr(&mem)
        ));
    }

    #[test]
    fn the_first_install_for_a_store_answers_while_it_lives() {
        let blob = emulator();
        let first: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
        let second: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
        let guard = install_plugin_state(&blob, Arc::clone(&first));
        let later = install_plugin_state(&blob, Arc::clone(&second));
        assert!(std::ptr::addr_eq(
            Arc::as_ptr(&plugin_state(&blob)),
            Arc::as_ptr(&first)
        ));
        drop(guard);
        assert!(std::ptr::addr_eq(
            Arc::as_ptr(&plugin_state(&blob)),
            Arc::as_ptr(&second)
        ));
        drop(later);
    }

    #[test]
    fn a_store_with_none_installed_keeps_its_own_registers() {
        let blob = emulator();
        let state = plugin_state(&blob);
        state.create("r", b"v").unwrap();
        let mut buf = [0u8; 8];
        let read = blob.read_register("r", &mut buf).unwrap().unwrap();
        assert_eq!(&buf[..read.len], b"v");
    }
}
