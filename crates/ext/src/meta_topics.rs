//! The seam a plugin names a change through: `meta.register` and
//! `meta.changed` (docs/specs/plugin-change-hint, Host API 1.0).
//!
//! A plugin registers a topic once and names it changed after it wrote the
//! state other nodes poll; each peer that registered the same topic is told
//! by a `meta.changed` lifecycle event and re-reads its own state. [`TopicSink`]
//! is the node's side. The bytes are the topic's name alone, so every tier
//! makes the same call, and [`TopicBackend`] turns the two operations into
//! sink calls and hands every other operation to the backend behind it.

use std::sync::Arc;

use crate::host::{Backend, HostError, Who};

/// The most bytes of a topic's name; the host adds `plugin/<id>/` before it.
pub const MAX_NAME_BYTES: usize = 48;

/// The kind of the lifecycle event that carries a peer's change: its tenant
/// is the plugin's id and its index is the topic's name.
pub const EVENT_KIND: &str = "meta.changed";

/// Whether `name` is one a plugin may use: short, lower-case letters, digits,
/// `.`, `-` and `_`, so it can never climb into another plugin's or the core's
/// topics.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
        })
        && !name.contains("..")
}

/// The node's side of the two operations.
pub trait TopicSink: Send + Sync {
    /// Has the node tell `plugin` when a peer names `name` changed.
    ///
    /// # Errors
    ///
    /// Why the node refused: past the plugin's topics, or the node's.
    fn register(&self, plugin: &str, name: &str) -> Result<(), HostError>;

    /// Names `name` changed to the peers; never blocks on one.
    ///
    /// # Errors
    ///
    /// The plugin never registered `name`.
    fn changed(&self, plugin: &str, name: &str) -> Result<(), HostError>;
}

/// Serves `meta.register` and `meta.changed` from a [`TopicSink`] and every
/// other operation from `rest`.
pub struct TopicBackend {
    sink: Arc<dyn TopicSink>,
    rest: Arc<dyn Backend>,
}

impl TopicBackend {
    /// A backend naming changes through `sink`, deferring the rest to `rest`.
    pub fn new(sink: Arc<dyn TopicSink>, rest: Arc<dyn Backend>) -> Self {
        Self { sink, rest }
    }
}

impl Backend for TopicBackend {
    fn supports(&self, capability: &crate::Capability) -> bool {
        matches!(capability, crate::Capability::MetaTopics) || self.rest.supports(capability)
    }

    fn call(&self, who: &Who<'_>, op: &str, input: &[u8]) -> Result<Vec<u8>, HostError> {
        if op != "meta.register" && op != "meta.changed" {
            return self.rest.call(who, op, input);
        }
        let name = std::str::from_utf8(input).map_err(|_| HostError::Invalid)?;
        if !valid_name(name) {
            return Err(HostError::Invalid);
        }
        if op == "meta.register" {
            self.sink.register(who.plugin, name)?;
        } else {
            self.sink.changed(who.plugin, name)?;
        }
        Ok(Vec::new())
    }
}
