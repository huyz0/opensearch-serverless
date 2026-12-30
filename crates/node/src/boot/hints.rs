//! The change hint at boot: a node that landed a change tells its peers the
//! topic, and each reads it now instead of at its poll. The core's topics are
//! registered here; a plugin registers its own on [`Hints::topics`].

use std::sync::Arc;
use std::time::Duration;

use oss_cluster::lease::Membership;
use oss_meta::{TOPIC_SCHEDULES, TOPIC_SETTINGS};
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use super::follow::Following;
use super::renew::Renewal;
use super::support::Held;
use crate::handlers::{Duplicate, Registry};
use crate::meta_hint::{
    DigestHandler, Epoch, HINT_GAP, HintHandler, Hinter, Prober, RelaySlot, Seen, Slot, Topics,
};
use crate::search::SearchService;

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

impl Hints {
    /// Has the cluster settings thread read when a peer hints it, the node
    /// tell peers the register generation it has applied, and `search` and
    /// `role`'s follow worker read their dynamic settings from the snapshot
    /// the thread keeps.
    pub(super) fn follow(
        &self,
        following: &Following,
        search: &SearchService<oss_blob::Shared>,
        role: &crate::writer::WriterRole,
    ) {
        self.settings.set(following.reread());
        search.set_settings(following.live(), Default::default());
        role.migration_nudges().set_settings(following.live());
        self.topics.track(TOPIC_SETTINGS, following.generation());
    }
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
    registry.add(DigestHandler::ACTION, DigestHandler::new(topics.clone()))?;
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
    client: &Arc<Client>,
    auth: &Arc<Authenticator>,
    membership: &Arc<Membership>,
    config: &super::NodeConfig,
    store: &Arc<dyn oss_blob::BlobStore>,
) -> (Option<Renewal>, oss_meta::ChangeHookGuard) {
    let (node_id, probe_every) = (
        config.node_id.as_str(),
        Duration::from_millis(config.meta.probe_millis),
    );
    let prober = Prober::new(
        Arc::clone(client),
        Arc::clone(auth),
        Held(Arc::clone(membership)),
        node_id,
        hints.topics.clone(),
    );
    let hinter = Arc::new(Hinter::new(
        Arc::clone(client),
        Arc::clone(auth),
        Held(Arc::clone(membership)),
        node_id,
        Arc::clone(&hints.seen),
    ));
    hints.relay.set(Arc::new(Arc::clone(&hinter)));
    let topics = hints.topics.clone();
    // For changes this node writes: another node in the same process (the
    // in-process test suites) has a hook of its own.
    let hook = oss_meta::install_change_hook(
        store,
        Arc::new(move |topic| {
            topics.apply(topic);
            hinter.notify(topic);
        }),
    );
    // The repair for a hint that did not arrive: a digest swapped with one
    // random peer a probe, no store request.
    let probe = Renewal::spawn_named("meta-probe", probe_every, move || {
        prober.probe();
    })
    .ok();
    (probe, hook)
}
