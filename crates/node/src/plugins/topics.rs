//! The node's side of a plugin's change hints (docs/specs/plugin-change-hint).
//!
//! A plugin registers a topic by name; the node files it as
//! `plugin/<id>/<name>` in the same registry the core's topics use, so one
//! hint on the wire serves both. A peer's hint becomes one `meta.changed`
//! lifecycle event for that plugin alone, and a plugin naming its own change
//! sends one hint. Both ends run at most once a gap per topic: the first
//! now, the rest as one when the gap ends, so a plugin that changes state
//! every second costs its peers one read a gap, not one a change.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use oss_ext::host::HostError;
use oss_ext::meta_topics::{EVENT_KIND, TopicSink};

use crate::lifecycle_bus::Bus;
use crate::meta_hint::{Coalesce, Topics};

/// The most topics one plugin may hold.
pub const MAX_PER_PLUGIN: usize = 8;

/// The shortest gap: a read a second for a topic changing without pause.
pub const GAP_FLOOR: Duration = Duration::from_secs(1);

/// The gap with nothing set: at most six reads a minute for one topic.
pub const GAP_DEFAULT: Duration = Duration::from_secs(10);

/// The environment variable holding the gap in milliseconds.
pub const GAP_VARIABLE: &str = "OSS_PLUGIN_HINT_GAP_MS";

/// The gap a setting names: the default when unset or not a number, never
/// below [`GAP_FLOOR`].
pub fn gap_from(setting: Option<&str>) -> Duration {
    setting
        .and_then(|text| text.trim().parse::<u64>().ok())
        .map_or(GAP_DEFAULT, |ms| Duration::from_millis(ms).max(GAP_FLOOR))
}

/// Names a topic changed to the peers.
pub type Announce = Arc<dyn Fn(&str) + Send + Sync>;

/// Every plugin's topics on this node.
pub struct PluginTopics {
    topics: Topics,
    bus: Bus,
    gap: Duration,
    announce: Announce,
    now: fn() -> u64,
    /// Each plugin's topics by name, with the gate its own announcements pass.
    mine: Mutex<HashMap<String, HashMap<String, Arc<Coalesce>>>>,
}

impl PluginTopics {
    /// Topics filed in `topics`, delivered through `bus`, announced with
    /// `announce` and held to `gap`.
    pub fn new(
        topics: Topics,
        bus: Bus,
        gap: Duration,
        announce: Announce,
        now: fn() -> u64,
    ) -> Self {
        Self {
            topics,
            bus,
            gap: gap.max(GAP_FLOOR),
            announce,
            now,
            mine: Mutex::default(),
        }
    }

    /// The node's own: change hints through the process-wide hook, the gap
    /// from `OSS_PLUGIN_HINT_GAP_MS`.
    pub fn for_node(topics: Topics, bus: Bus) -> Self {
        let setting = std::env::var(GAP_VARIABLE).ok();
        Self::new(
            topics,
            bus,
            gap_from(setting.as_deref()),
            Arc::new(oss_meta::announce_change),
            crate::clock::now_millis,
        )
    }
}

impl TopicSink for PluginTopics {
    fn register(&self, plugin: &str, name: &str) -> Result<(), HostError> {
        let mut mine = self.mine.lock().unwrap_or_else(PoisonError::into_inner);
        let held = mine.entry(plugin.to_owned()).or_default();
        if held.contains_key(name) {
            return Ok(());
        }
        if held.len() >= MAX_PER_PLUGIN {
            return Err(HostError::Budget);
        }
        let full = format!("plugin/{plugin}/{name}");
        let (bus, owner, topic, now) = (
            self.bus.clone(),
            plugin.to_owned(),
            name.to_owned(),
            self.now,
        );
        let read = Arc::new(move || bus.publish_to(&owner, EVENT_KIND, &topic, now()));
        if !self.topics.register(&full, self.gap, read) {
            return Err(HostError::Unavailable);
        }
        let announce = Arc::clone(&self.announce);
        let said = full.clone();
        held.insert(
            name.to_owned(),
            Arc::new(Coalesce::new(self.gap, Arc::new(move || announce(&said)))),
        );
        Ok(())
    }

    fn changed(&self, plugin: &str, name: &str) -> Result<(), HostError> {
        let gate = self
            .mine
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(plugin)
            .and_then(|held| held.get(name))
            .cloned()
            .ok_or(HostError::Invalid)?;
        gate.fire();
        Ok(())
    }
}

/// The backend that serves `meta.register` and `meta.changed` for the node,
/// and every other operation from `rest`.
pub fn topic_backend(
    topics: Topics,
    bus: &Bus,
    rest: Arc<dyn oss_ext::host::Backend>,
) -> Arc<dyn oss_ext::host::Backend> {
    Arc::new(oss_ext::meta_topics::TopicBackend::new(
        Arc::new(PluginTopics::for_node(topics, bus.clone())),
        rest,
    ))
}
