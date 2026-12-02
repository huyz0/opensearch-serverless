//! The change hint at boot: a node that landed a change tells its peers the
//! topic, and each reads it now instead of at its poll. The core's topics are
//! registered here; a plugin registers its own on [`Hints::topics`].

use std::sync::Arc;

use oss_cluster::lease::Membership;
use oss_meta::{TOPIC_SCHEDULES, TOPIC_SETTINGS};
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use super::support::Held;
use crate::handlers::{Duplicate, Registry};
use crate::meta_hint::{Epoch, HINT_GAP, HintHandler, Hinter, RelaySlot, Seen, Slot, Topics};

/// What the node's loops read to be hurried, and where components register.
pub(super) struct Hints {
    /// The hints this node has handled, shared with its hinter.
    seen: Arc<Seen>,
    /// Where the handler passes a hint on, once the node can send.
    relay: Arc<RelaySlot>,
    /// Every topic the node answers.
    pub(super) topics: Topics,
    /// The cluster settings read, once the thread that polls them exists.
    pub(super) settings: Arc<Slot>,
    /// Counts schedule hints; each scheduler loop compares.
    pub(super) schedules: Arc<Epoch>,
}

/// Has the node answer a peer's hint, with the core's topics registered.
///
/// # Errors
///
/// [`Duplicate`] when the action has a handler.
pub(super) fn register(registry: &mut Registry) -> Result<Hints, Duplicate> {
    let settings = Arc::new(Slot::default());
    let schedules = Arc::new(Epoch::default());
    let topics = Topics::default();
    let slot = Arc::clone(&settings);
    topics.register(TOPIC_SETTINGS, HINT_GAP, Arc::new(move || slot.run()));
    let epoch = Arc::clone(&schedules);
    topics.register(TOPIC_SCHEDULES, HINT_GAP, Arc::new(move || epoch.bump()));
    let seen = Arc::new(Seen::default());
    let relay = Arc::new(RelaySlot::default());
    registry.add(
        HintHandler::ACTION,
        HintHandler::relaying(topics.clone(), Arc::clone(&seen), Arc::clone(&relay)),
    )?;
    Ok(Hints {
        seen,
        relay,
        topics,
        settings,
        schedules,
    })
}

/// Tells the peers of each change this process makes, and applies it here at
/// once: the node that wrote it does not wait for a poll either.
pub(super) fn start(
    hints: &Hints,
    client: Arc<Client>,
    auth: &Arc<Authenticator>,
    membership: &Arc<Membership>,
    node_id: &str,
) {
    let hinter = Arc::new(Hinter::new(
        client,
        Arc::clone(auth),
        Held(Arc::clone(membership)),
        node_id,
        Arc::clone(&hints.seen),
    ));
    hints.relay.set(Arc::new(Arc::clone(&hinter)));
    let topics = hints.topics.clone();
    oss_meta::set_change_hook(Arc::new(move |topic| {
        topics.apply(topic);
        hinter.notify(topic);
    }));
}
