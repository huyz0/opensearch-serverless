//! Where a node's index and node events go: a handle the services that
//! create and delete indexes hold from the start, and the plugin system
//! fills in once it is loaded (docs/specs/plugin-system AC-17).
//!
//! Until something is set, an event is dropped; publishing never blocks and
//! makes no request.

use std::sync::{Arc, OnceLock};

use oss_ext::lifecycle::Event;

/// Whatever takes events: the plugin dispatcher.
pub trait Events: Send + Sync {
    /// Offers `event`; never blocks.
    fn publish(&self, event: &Event);

    /// Offers `event` to the one plugin `plugin`, when it subscribed; never
    /// blocks. A sink with no plugins of its own offers it as `publish` does.
    fn publish_to(&self, _plugin: &str, event: &Event) {
        self.publish(event);
    }
}

/// A shared, fill-once handle to the event sink.
#[derive(Clone, Default)]
pub struct Bus(Arc<OnceLock<Arc<dyn Events>>>, Arc<Slot>);

/// Where the loaded plugins are kept for the host threads that call a
/// point themselves (the membership provider).
#[derive(Default)]
struct Slot {
    #[cfg(feature = "reader")]
    registry: OnceLock<Arc<crate::plugins::Registry>>,
}

impl Bus {
    /// Sets where events go. Only the first call has an effect; whether it did.
    pub fn set(&self, events: Arc<dyn Events>) -> bool {
        self.0.set(events).is_ok()
    }

    /// Keeps the loaded plugins. Only the first call has an effect.
    #[cfg(feature = "reader")]
    pub fn set_registry(&self, registry: Arc<crate::plugins::Registry>) {
        let _ = self.1.registry.set(registry);
    }

    /// The loaded plugins, once the plugin system is installed.
    #[cfg(feature = "reader")]
    pub fn registry(&self) -> Option<Arc<crate::plugins::Registry>> {
        self.1.registry.get().cloned()
    }

    /// Publishes one event of `kind` to the one plugin `plugin` only: what a
    /// plugin's own topic carries.
    pub fn publish_to(&self, plugin: &str, kind: &str, index: &str, at_ms: u64) {
        if let Some(events) = self.0.get() {
            events.publish_to(
                plugin,
                &Event {
                    kind: kind.to_owned(),
                    tenant: String::new(),
                    index: index.to_owned(),
                    at_ms,
                    data: String::new(),
                },
            );
        }
    }

    /// Publishes one event of `kind` carrying `data` to the one plugin
    /// `plugin` only, when it subscribed.
    pub fn publish_data_to(&self, plugin: &str, kind: &str, data: &str, at_ms: u64) {
        if let Some(events) = self.0.get() {
            events.publish_to(
                plugin,
                &Event {
                    kind: kind.to_owned(),
                    tenant: String::new(),
                    index: String::new(),
                    at_ms,
                    data: data.to_owned(),
                },
            );
        }
    }

    /// Publishes one event of `kind` that happened to `index` at `at_ms`,
    /// for `tenant` (empty when it is the node's).
    pub fn publish(&self, kind: &str, tenant: &str, index: &str, at_ms: u64) {
        if let Some(events) = self.0.get() {
            events.publish(&Event {
                kind: kind.to_owned(),
                tenant: tenant.to_owned(),
                index: index.to_owned(),
                at_ms,
                data: String::new(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct Rec(Mutex<Vec<Event>>);

    impl Events for Rec {
        fn publish(&self, event: &Event) {
            self.0.lock().unwrap().push(event.clone());
        }
    }

    #[test]
    fn an_event_before_anything_is_set_is_dropped_and_after_it_is_delivered() {
        let bus = Bus::default();
        bus.publish("index.created", "t", "a", 1);
        let rec = Arc::new(Rec::default());
        assert!(bus.set(rec.clone()));
        assert!(
            !bus.set(Arc::new(Rec::default())),
            "only the first set counts"
        );
        bus.clone().publish("index.deleted", "t", "a", 2);
        let got = rec.0.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, "index.deleted");
        assert_eq!(
            (got[0].tenant.as_str(), got[0].index.as_str(), got[0].at_ms),
            ("t", "a", 2)
        );
    }
}
