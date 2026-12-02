//! Tells the process that something other nodes poll has just changed, so a
//! node can hurry them. A change is named by a topic string; this crate names
//! its own two and anything above it names more.
//!
//! The hook is advisory. Nothing here reads or writes the store, and a
//! process that sets none (every test, a tool) loses nothing: peers read
//! the same state at their next poll.
//!
//! A node installs its hook for the store it writes through, and a writer
//! announces with its store: the change reaches the hooks installed for that
//! store. When none is, it reaches the node's hook if the process holds only
//! one, so a process with one node is told of every change, whatever store
//! wrote it, as before; with several (the in-process test suites) a change no
//! node wrote reaches none of them. A hook set for every store
//! ([`set_change_hook`]) hears every change.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use oss_blob::BlobStore;

/// The cluster settings register.
pub const TOPIC_SETTINGS: &str = "core/cluster-settings";

/// A schedule registry or a tenant's monitor index: what a scheduler reads at
/// a refresh.
pub const TOPIC_SCHEDULES: &str = "core/schedules";

type Hook = Arc<dyn Fn(&str) + Send + Sync>;

/// One installed hook, and the store it answers for (none for the
/// process-wide one).
struct Entry {
    id: u64,
    store: Option<Weak<dyn BlobStore>>,
    hook: Hook,
}

// ALLOC: grows by one entry a node in the process, at its start.
static HOOKS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Removes its hook when dropped.
#[must_use = "the hook is removed when this is dropped"]
pub struct ChangeHookGuard {
    id: u64,
}

impl Drop for ChangeHookGuard {
    fn drop(&mut self) {
        hooks().retain(|e| e.id != self.id);
    }
}

fn hooks() -> std::sync::MutexGuard<'static, Vec<Entry>> {
    HOOKS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sets the function called with a topic after a change lands, for a change
/// written through any store; replaces any earlier one set this way.
pub fn set_change_hook(hook: Hook) {
    let mut hooks = hooks();
    hooks.retain(|e| e.store.is_some());
    hooks.push(Entry {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        store: None,
        hook,
    });
}

/// Installs `hook` for changes written through `store`, until the guard
/// drops. The guard holds the store weakly, so a store dropped first is
/// never matched by a new one at its address.
pub fn install_change_hook(store: &Arc<dyn BlobStore>, hook: Hook) -> ChangeHookGuard {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    // ALLOC: one entry a node, at its start.
    hooks().push(Entry {
        id,
        store: Some(Arc::downgrade(store)),
        hook,
    });
    ChangeHookGuard { id }
}

/// Names `topic` as changed to every hook. The hooks must not block.
pub fn announce_change(topic: &str) {
    call(&chosen(None), topic);
}

/// Names `topic`, changed through `store`, to the hooks installed for that
/// store, or, when none is, to the one installed if there is only one; and
/// to any hook set for every store. The hooks must not block.
pub fn announce_change_in(store: &Arc<dyn BlobStore>, topic: &str) {
    call(&chosen(Some(store)), topic);
}

/// The hooks a change through `store` reaches, cloned out of the lock so a
/// hook that writes (and announces) cannot deadlock.
fn chosen(store: Option<&Arc<dyn BlobStore>>) -> Vec<Hook> {
    let hooks = hooks();
    let Some(store) = store else {
        // ALLOC: at most one entry a node in the process, once an announce.
        return hooks.iter().map(|e| Arc::clone(&e.hook)).collect();
    };
    let installed = hooks.iter().filter(|e| e.store.is_some()).count();
    let reaches = |e: &&Entry| match &e.store {
        None => true,
        Some(w) => installed == 1 || std::ptr::addr_eq(w.as_ptr(), Arc::as_ptr(store)),
    };
    let chosen = hooks.iter().filter(reaches).map(|e| Arc::clone(&e.hook));
    // ALLOC: at most one entry a node in the process, once an announce.
    chosen.collect()
}

fn call(hooks: &[Hook], topic: &str) {
    for hook in hooks {
        hook(topic);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_reaches_the_hook_and_without_one_is_dropped() {
        // One test owns the process-wide hook.
        announce_change(TOPIC_SETTINGS);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        set_change_hook(Arc::new(move |t| {
            sink.lock().expect("lock").push(t.to_owned())
        }));
        announce_change(TOPIC_SETTINGS);
        announce_change("plugin/own");
        assert_eq!(
            *seen.lock().expect("lock"),
            [TOPIC_SETTINGS.to_owned(), "plugin/own".to_owned()]
        );
    }
}
