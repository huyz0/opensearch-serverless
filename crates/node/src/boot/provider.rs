//! The membership provider's thread: asks the provider what changed and
//! runs the refresh the node already has when it did, at most once a second.
//!
//! The provider is a hint. Every consumer reads the in-memory view, and the
//! node's own refresh cadence runs whatever this thread does, so a provider
//! that errors, hangs or lists nothing changes nothing.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_cluster::lease::Membership;
use oss_cluster::provider::{
    Candidate, MAX_PERIOD, MIN_PERIOD, MembershipProvider, Token, Trigger, by_name,
};
use oss_types::provider::{Scope, Seam};

use super::{BootError, NodeConfig, renew::Renewal};
use crate::lease_announce::{ANNOUNCE_GAP, ReadClock};

/// How often the thread looks at its clock; in memory only.
const TICK: Duration = Duration::from_millis(500);

/// What the loop refreshes: the node's view of the fleet.
pub trait Target: Send + Sync {
    /// Refreshes, also reading the leases of `named`; the ids live in the
    /// view afterwards, `None` when the refresh failed.
    fn refresh(&self, named: &[String]) -> Option<Vec<String>>;
}

impl Target for Membership {
    fn refresh(&self, named: &[String]) -> Option<Vec<String>> {
        let seen = self.refresh_naming(named).ok()?;
        Some(seen.live.iter().map(|l| l.node_id.clone()).collect())
    }
}

/// One provider, polled on a clock the caller passes.
pub struct ProviderLoop {
    provider: Arc<dyn MembershipProvider>,
    target: Arc<dyn Target>,
    me: Candidate,
    clock: Arc<ReadClock>,
    seen: u64,
    trigger: Trigger,
    period: u64,
    token: Token,
    started: bool,
    next_poll: u64,
}

impl ProviderLoop {
    /// A loop over `provider`, or `None` for one with nothing to poll.
    /// `max_members` bounds what it keeps; the period is clamped to 1 to 30 s.
    pub fn new(
        provider: Arc<dyn MembershipProvider>,
        target: Arc<dyn Target>,
        me: Candidate,
        max_members: usize,
        clock: Arc<ReadClock>,
    ) -> Option<Self> {
        let period = provider.period()?.clamp(MIN_PERIOD, MAX_PERIOD);
        Some(Self {
            provider,
            target,
            me,
            seen: clock.stamps(),
            clock,
            trigger: Trigger::new(ANNOUNCE_GAP, max_members),
            period: u64::try_from(period.as_millis()).unwrap_or(u64::MAX),
            token: Token::default(),
            started: false,
            next_poll: 0,
        })
    }

    /// Does what is due at `now` (milliseconds on a clock that only moves
    /// forward): the first call starts the provider, later ones poll once a
    /// period, and a refresh runs when the trigger allows one.
    pub fn step(&mut self, now: u64) {
        if !self.started {
            self.started = true;
            self.next_poll = now.saturating_add(self.period);
            if let Ok(first) = self.provider.start(&self.me) {
                self.token = first.token;
                crate::platform_view::shared().set(names_of(&first));
                self.trigger.changed(now, &first);
            }
        } else if now >= self.next_poll {
            self.next_poll = now.saturating_add(self.period);
            match self.provider.poll(self.token) {
                Ok(Some(changed)) => {
                    self.token = changed.token;
                    crate::platform_view::shared().set(names_of(&changed));
                    self.trigger.changed(now, &changed);
                }
                // Unchanged: the listing still holds, as of now.
                Ok(None) => crate::platform_view::shared().touch(),
                Err(_) => {}
            }
        }
        let stamps = self.clock.stamps();
        if stamps != self.seen {
            self.seen = stamps;
            let ago = self.clock.since().unwrap_or_default();
            let ago = u64::try_from(ago.as_millis()).unwrap_or(u64::MAX);
            self.trigger.note_run(now.saturating_sub(ago));
        }
        if let Some(named) = self.trigger.due(now) {
            self.clock.stamp();
            self.seen = self.clock.stamps();
            match self.target.refresh(&named) {
                Some(live) => {
                    let found = |id: &str| live.iter().any(|l| l == id);
                    self.trigger.refreshed(now, &named, Some(&found));
                }
                None => self.trigger.refreshed(now, &named, None),
            }
        }
    }

    /// Tells the provider this node is leaving.
    pub fn stop(&self) {
        self.provider.stop(&self.me);
    }
}

// The node names of an answer, the ones the platform could name.
fn names_of(answer: &oss_cluster::provider::Candidates) -> Vec<String> {
    // ALLOC: one list of node names a provider answer, at most the fleet.
    answer
        .items
        .iter()
        .filter_map(|c| c.node_id.clone())
        .collect()
}

/// The membership seam (ADR 0197): `serverless.membership.provider` names a
/// built-in provider here, or `plugin:<id>` for one a plugin serves, which
/// registers at assembly and so is resolved by [`plugin`], not by this table.
pub(crate) const MEMBERSHIP: Seam<NodeConfig, dyn MembershipProvider> = Seam::new(
    "membership",
    "serverless.membership.provider",
    Scope::ClusterAtStart,
    "s3-lease",
    &[
        ("s3-lease", lease),
        (oss_cluster::provider::SEEDS, seeds),
        ("kubernetes", kubernetes_provider),
    ],
);

fn lease(_: &NodeConfig) -> Result<Arc<dyn MembershipProvider>, String> {
    by_name("s3-lease").ok_or_else(|| "this build has no lease provider".to_owned())
}

/// The seeds are asked by the lease thread's view source, not by a poll:
/// see [`super::renew::view_source`].
fn seeds(_: &NodeConfig) -> Result<Arc<dyn MembershipProvider>, String> {
    by_name(oss_cluster::provider::SEEDS)
        .ok_or_else(|| "this build has no seeds provider".to_owned())
}

fn kubernetes_provider(config: &NodeConfig) -> Result<Arc<dyn MembershipProvider>, String> {
    kubernetes(config).map_err(|e| e.to_string())
}

/// The provider the settings name.
fn build(
    config: &NodeConfig,
    events: &crate::lifecycle_bus::Bus,
) -> Result<Option<Arc<dyn MembershipProvider>>, BootError> {
    let name = &config.membership.provider;
    if let Some(id) = name.strip_prefix(super::config::membership::PLUGIN) {
        return Ok(plugin(id, config, events));
    }
    MEMBERSHIP
        .build(name, config)
        .map(Some)
        .map_err(|e| BootError::Cluster(e.to_string()))
}

/// The plugin `id` as the provider, or none with the reason on stderr: a
/// provider that cannot be had leaves the node on its own lease reads.
fn plugin(
    id: &str,
    config: &NodeConfig,
    events: &crate::lifecycle_bus::Bus,
) -> Option<Arc<dyn MembershipProvider>> {
    let made = events
        .registry()
        .ok_or_else(|| "the plugin system is not installed".to_owned())
        .and_then(|registry| {
            crate::plugins::PluginProvider::of(
                &registry,
                id,
                config.membership.poll,
                crate::clock::now_millis,
            )
        });
    match made {
        Ok(provider) => Some(Arc::new(provider)),
        Err(why) => {
            oss_obs::warn!(
                "membership provider plugin failed; the node runs on its leases",
                plugin = &id.to_string(),
                why = &why.to_string()
            );
            None
        }
    }
}

#[cfg(feature = "kubernetes")]
fn kubernetes(config: &NodeConfig) -> Result<Arc<dyn MembershipProvider>, BootError> {
    use crate::membership_k8s::{KubernetesProvider, Settings, Timing};
    let k = config
        .membership
        .kubernetes
        .as_ref()
        .ok_or_else(|| BootError::Cluster("kubernetes settings".to_owned()))?;
    let namespace = match &k.namespace {
        Some(n) => n.clone(),
        None => crate::membership_k8s::service_account_namespace()
            .map_err(|e| BootError::Cluster(format!("service account namespace: {e}")))?,
    };
    let settings = Settings {
        api: k.api.clone(),
        namespace,
        service: k.service.clone(),
        token_file: k.token_file.clone().into(),
        ca_file: k.api.starts_with("https").then(|| k.ca_file.clone().into()),
        port_name: k.port_name.clone(),
        pod_is_node_id: k.pod_is_node_id,
        label_selector: k.label_selector.clone(),
    };
    KubernetesProvider::spawn(settings, Timing::production(config.membership.poll))
        .map(|p| Arc::new(p) as Arc<dyn MembershipProvider>)
        .map_err(|e| BootError::Cluster(format!("kubernetes membership: {e}")))
}

#[cfg(not(feature = "kubernetes"))]
fn kubernetes(_: &NodeConfig) -> Result<Arc<dyn MembershipProvider>, BootError> {
    Err(BootError::Cluster(
        "the kubernetes membership provider needs a build with the `kubernetes` feature".to_owned(),
    ))
}

/// Starts the thread for the configured provider, or nothing for one with
/// no period (the leases alone start no thread). Dropping the result stops
/// the thread and tells the provider the node is leaving.
///
/// # Errors
///
/// [`BootError`] when the thread cannot start.
pub(super) fn start(
    membership: &Arc<Membership>,
    config: &NodeConfig,
    advertise: &str,
    events: &crate::lifecycle_bus::Bus,
    clock: &Arc<ReadClock>,
) -> Result<Option<Renewal>, BootError> {
    let Some(provider) = build(config, events)? else {
        return Ok(None);
    };
    let me = Candidate {
        node_id: Some(config.node_id.clone()),
        address: advertise.to_owned(),
    };
    let target: Arc<dyn Target> = Arc::clone(membership) as Arc<dyn Target>;
    let Some(looping) = ProviderLoop::new(
        provider,
        target,
        me,
        membership.max_members(),
        Arc::clone(clock),
    ) else {
        return Ok(None);
    };
    let looping = Arc::new(Mutex::new(looping));
    let ticking = Arc::clone(&looping);
    let begun = Instant::now();
    Renewal::spawn_closing(
        "membership-provider",
        TICK,
        move || {
            let now = u64::try_from(begun.elapsed().as_millis()).unwrap_or(u64::MAX);
            ticking
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .step(now);
        },
        move || {
            looping
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .stop()
        },
    )
    .map(Some)
    .map_err(|e| BootError::Cluster(format!("membership provider thread: {e}")))
}

#[cfg(test)]
mod tests;
