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

use super::{BootError, NodeConfig, renew::Renewal};
use crate::lease_announce::ANNOUNCE_GAP;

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
    ) -> Option<Self> {
        let period = provider.period()?.clamp(MIN_PERIOD, MAX_PERIOD);
        Some(Self {
            provider,
            target,
            me,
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
                self.trigger.changed(now, &first);
            }
        } else if now >= self.next_poll {
            self.next_poll = now.saturating_add(self.period);
            if let Ok(Some(changed)) = self.provider.poll(self.token) {
                self.token = changed.token;
                self.trigger.changed(now, &changed);
            }
        }
        if let Some(named) = self.trigger.due(now) {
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
) -> Result<Option<Renewal>, BootError> {
    let provider = by_name(&config.membership.provider)
        .ok_or_else(|| BootError::Cluster("membership provider".to_owned()))?;
    let me = Candidate {
        node_id: Some(config.node_id.clone()),
        address: advertise.to_owned(),
    };
    let target: Arc<dyn Target> = Arc::clone(membership) as Arc<dyn Target>;
    let Some(looping) = ProviderLoop::new(provider, target, me, super::MAX_MEMBERS) else {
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
