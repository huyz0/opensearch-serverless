//! Tells the process that something other nodes poll has just changed, so a
//! node can hurry them. A change is named by a topic string; this crate names
//! its own two and anything above it names more.
//!
//! The hook is advisory. Nothing here reads or writes the store, and a
//! process that sets none (every test, a tool) loses nothing: peers read
//! the same state at their next poll.

use std::sync::{Arc, Mutex, PoisonError};

/// The cluster settings register.
pub const TOPIC_SETTINGS: &str = "core/cluster-settings";

/// A schedule registry or a tenant's monitor index: what a scheduler reads at
/// a refresh.
pub const TOPIC_SCHEDULES: &str = "core/schedules";

type Hook = Arc<dyn Fn(&str) + Send + Sync>;

static HOOK: Mutex<Option<Hook>> = Mutex::new(None);

/// Sets the function called with a topic after a change lands; replaces any
/// earlier one.
pub fn set_change_hook(hook: Hook) {
    *HOOK.lock().unwrap_or_else(PoisonError::into_inner) = Some(hook);
}

/// Names `topic` as changed to the hook, if one is set. The hook must not
/// block.
pub fn announce_change(topic: &str) {
    let hook = HOOK.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if let Some(hook) = hook {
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
