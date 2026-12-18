//! Revoking a refused peer's lease before it expires (ADR 0016, point 7).
//!
//! A forward to a lease's holder that is refused at the TCP connect
//! (ECONNREFUSED: the host answered and nothing listens on the port) means
//! the process is gone while its lease still runs for up to a lifetime. A
//! node binds its transport before its first lease and keeps it until the
//! lease is released, so a live node's port never refuses. This revokes
//! such a lease early, so the normal takeover moves its shards a lifetime
//! sooner. A timeout, a reset mid-call or any other failure never revokes:
//! those cannot tell a dead process from a busy one.
//!
//! It revokes only when every check holds, each a reason to decline:
//! the lease read now names the process called (ephemeral id and address);
//! it was renewed at least 2 s ago, plus the skew margin; a bare connect at
//! least 500 ms after the first refusal is refused too; no revocation of
//! that process is running on this node; and none was declined for it in
//! the last lifetime. Then the lease is swapped to a revoked copy at the
//! generation read, so a renewal in between wins. A false positive costs a
//! needless handover, never two writers: the write log and shard heads
//! fence.
//!
//! On by default (`serverless.lease.early_revoke`): the stall it cuts is
//! measured in `tests/leave_window.rs`. The
//! Java shell has no early revocation; Java nodes treat the revoked lease as
//! dead and take part in the takeover unchanged.
//!
//! Costs one lease read and one swap a detecting node (one more read when
//! the swap loses), and nothing while the fleet is healthy: what was
//! decided for a process is remembered for a lifetime (a store failure for
//! a second), so refusals at the forward rate cost no more. Last-renewed is
//! taken as expiry less this node's lifetime, so the fleet must run one
//! lifetime before the setting is turned on.

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::SwapOutcome;
use oss_format::MAX_LEASE_BYTES;
use oss_types::settings::{BoolSetting, ChoiceSetting, LongSetting, Scope, Setting};

use super::lock;
use super::membership::Membership;

/// `serverless.lease.early_revoke`: revoke a refused peer's lease before
/// it expires. Default `true`.
pub const EARLY_REVOKE: BoolSetting = BoolSetting::new(
    "serverless.lease.early_revoke",
    true,
    Scope::Node,
    "Revoke the lease of a peer whose transport port refuses connections, \
     confirmed by a second refused connect, before the lease expires.",
);

/// `serverless.lease.ttl_millis`: how long a lease lives, the Java shell's
/// key. A node reads it once, when it starts: its renewal cadence, drain
/// settle and the windows sized from it are fixed for its run, so a change
/// rolls out with a restart. Each lease carries the expiry its holder
/// stamped, so nodes need not agree on it.
pub const LEASE_TTL: LongSetting = LongSetting::new(
    "serverless.lease.ttl_millis",
    60_000,
    3_000,
    3_600_000,
    Scope::Node,
    "How long a node's lease lives, in milliseconds, at least 3 s: it renews every third of it, \
     one register swap a renewal. Read when a node starts.",
);

/// `serverless.lease.peer_view`: take the fleet view from a peer when one
/// holds a young one, and read the store only when none does. Default
/// `true`, on its fleet measurements (docs/specs/peer-view); read when a
/// node starts.
pub const PEER_VIEW: BoolSetting = BoolSetting::new(
    "serverless.lease.peer_view",
    true,
    Scope::Node,
    "Take the fleet's lease view from a peer that read the store within one refresh period, \
     and read the store only when no peer has one. Read when a node starts.",
);

/// `serverless.lease.heartbeat`: off, `verdict` (peers may declare a silent
/// node dead and revoke its lease early) or `anchor` (the lease is also
/// stamped long and renewed rarely). Default `verdict`, measured on fleets
/// (docs/specs/zone-loss-takeover).
pub const HEARTBEAT: ChoiceSetting = ChoiceSetting::new(
    "serverless.lease.heartbeat",
    "verdict",
    &["off", "verdict", "anchor"],
    Scope::Node,
    "Judge peers by heartbeats: off, verdict (revoke a silent peer early) \
     or anchor (also stamp the lease long and renew it rarely).",
)
.dynamic();

/// `serverless.lease.heartbeat.zone_verdict`: under `verdict` or `anchor`,
/// an observer whose unanswered sampled peers are all in the suspect's zone,
/// in a fleet of three zones or more, judges instead of standing down, and
/// revokes only a lease that missed two renewals, a lost zone counting as one
/// verdict against the cap (docs/specs/zone-loss-takeover). Default `true`,
/// measured on fleets with the heartbeat.
pub const ZONE_VERDICT: BoolSetting = BoolSetting::new(
    "serverless.lease.heartbeat.zone_verdict",
    true,
    Scope::Node,
    "With heartbeat verdicts on, take a verdict when the peers that do not answer are all in the \
     suspect's zone (three zones or more), revoking only a lease that missed two renewals, and count \
     a lost zone as one verdict against the cap.",
)
.dynamic();

/// `serverless.lease.digest.fast_min_members`: from how many live members
/// the digest is written every sixth of a lifetime instead of every third
/// (0: never).
pub const DIGEST_FAST_MIN_MEMBERS: LongSetting = LongSetting::new(
    "serverless.lease.digest.fast_min_members",
    20,
    0,
    100_000,
    Scope::Node,
    "From how many live members the lease digest is written twice a renewal period, so readers \
     stop reading leases one by one (one digest write more a period); 0 never.",
)
.dynamic();

/// Every setting this crate defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    EARLY_REVOKE.setting(),
    LEASE_TTL.setting(),
    PEER_VIEW.setting(),
    HEARTBEAT.setting(),
    ZONE_VERDICT.setting(),
    DIGEST_FAST_MIN_MEMBERS.setting(),
];

/// Whether the process a lease names is gone: its transport port, bound
/// before its first lease and kept to its last, refuses a connect. A node
/// started under the id of one that was killed takes the lease over at
/// once on this, instead of refusing to start until the lease runs out.
///
/// Two refused connects a moment apart are needed, as early revoke needs a
/// confirming one: one refusal can be a restart in flight or a firewall that
/// answers with a reset.
pub(super) fn holder_is_gone(address: &str) -> bool {
    let Ok(address) = address.parse::<SocketAddr>() else {
        return false;
    };
    let probe = TcpProbe::default();
    probe.refused(address) && {
        std::thread::sleep(Duration::from_millis(TAKEOVER_CONFIRM_MILLIS));
        probe.refused(address)
    }
}

/// The wait between the two refused connects a takeover needs.
const TAKEOVER_CONFIRM_MILLIS: u64 = 200;

/// How long ago a lease must have been renewed, beyond the skew margin,
/// for a refusal to revoke it: a process that renewed this recently was
/// live a moment ago, so a refusal now is more likely a restart in flight.
pub const MIN_RENEWED_AGO_MILLIS: i64 = 2_000;

/// How long after the first refusal the confirming connect is made.
pub const CONFIRM_AFTER_MILLIS: i64 = 500;

/// How long the confirming connect may take; past it, nothing is revoked.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(1);

/// Whether a bare TCP connect to an address is refused.
pub trait ConnectProbe: Send + Sync {
    /// True only when the connect was refused: a timeout, a success or any
    /// other error is false.
    fn refused(&self, address: SocketAddr) -> bool;
}

/// [`ConnectProbe`] over a real socket, closed at once.
#[derive(Debug, Clone, Copy)]
pub struct TcpProbe {
    /// The longest the connect may take.
    pub timeout: Duration,
}

impl Default for TcpProbe {
    fn default() -> Self {
        Self {
            timeout: CONFIRM_TIMEOUT,
        }
    }
}

impl ConnectProbe for TcpProbe {
    fn refused(&self, address: SocketAddr) -> bool {
        matches!(
            TcpStream::connect_timeout(&address, self.timeout),
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused
        )
    }
}

/// What a refusal led to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The setting is off: nothing was read.
    Off,
    /// The lease was swapped to a revoked copy here.
    Revoked,
    /// The process called no longer holds a running lease: none, revoked,
    /// expired, or one of a later process. The normal takeover applies.
    Gone,
    /// Nothing was revoked, for this reason.
    Declined(Declined),
}

/// Why a refusal did not revoke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Declined {
    /// A revocation of this process is running on this node.
    InFlight,
    /// One was declined for this process within the last lifetime, or the
    /// store failed for it within the last second.
    RecentlyDeclined,
    /// The cache of processes judged holds `max_members`, counting those
    /// being judged now: refusing is the safe answer.
    Crowded,
    /// The lease names this process at another address.
    AnotherAddress,
    /// The lease was renewed too recently.
    RenewedRecently,
    /// The confirming connect was not refused.
    Answered,
    /// The lease changed between the read and the swap, and is not
    /// revoked: renewed.
    Renewed,
    /// The store failed, or the lease did not parse or fit.
    Store,
}

/// How long a store failure keeps a process from being tried again.
const STORE_RETRY_MILLIS: i64 = 1_000;

#[derive(Default)]
struct State {
    running: HashSet<String>,
    // Process key to what was decided for it and when that stops counting,
    // epoch millis. A process never returns under the same ephemeral id,
    // so `Gone` and `Revoked` hold for good; a lifetime is enough.
    judged: HashMap<String, (Judged, i64)>,
}

#[derive(Clone, Copy)]
enum Judged {
    Gone,
    Declined,
}

/// Early revocation over one node's membership.
pub struct EarlyRevoke {
    membership: Arc<Membership>,
    probe: Arc<dyn ConnectProbe>,
    enabled: bool,
    state: Mutex<State>,
}

/// Ends a revocation's single-flight claim when dropped.
struct Claim<'a> {
    state: &'a Mutex<State>,
    key: &'a str,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        lock(self.state).running.remove(self.key);
    }
}

impl EarlyRevoke {
    /// Early revocation over `membership`'s leases, confirming with
    /// `probe`; `enabled` is [`EARLY_REVOKE`] as the node read it.
    pub fn new(membership: Arc<Membership>, probe: Arc<dyn ConnectProbe>, enabled: bool) -> Self {
        Self {
            membership,
            probe,
            enabled,
            state: Mutex::new(State::default()),
        }
    }

    /// Whether the setting is on.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Called when a connect to `node_id`'s process `ephemeral_id` at
    /// `address` was refused at `first_refused_at_millis` (this node's
    /// clock). Blocks until 500 ms after that refusal (at most 500 ms) for
    /// the confirming connect, then up to [`CONFIRM_TIMEOUT`] for it.
    pub fn on_refused(
        &self,
        node_id: &str,
        ephemeral_id: &str,
        address: SocketAddr,
        first_refused_at_millis: i64,
    ) -> Verdict {
        if !self.enabled {
            return Verdict::Off;
        }
        // ALLOC: one key a refusal, the ids' length.
        let key = format!("{node_id}#{ephemeral_id}");
        let _claim = match self.claim(&key) {
            Ok(claim) => claim,
            Err(remembered) => return remembered,
        };
        let verdict = self.decide(node_id, ephemeral_id, address, first_refused_at_millis);
        let ttl = self.membership.config.ttl_millis;
        let (judged, lasts) = match verdict {
            Verdict::Revoked | Verdict::Gone => (Judged::Gone, ttl),
            Verdict::Declined(Declined::Store | Declined::RenewedRecently) => {
                (Judged::Declined, STORE_RETRY_MILLIS)
            }
            _ => (Judged::Declined, ttl),
        };
        let until = self.membership.clock.now_millis().saturating_add(lasts);
        // ALLOC: one entry a process judged, at most max_members (claim).
        lock(&self.state)
            .judged
            .insert(key.clone(), (judged, until));
        verdict
    }

    /// Takes the single-flight claim on `key`, unless one is running, the
    /// process was judged recently (answered from memory, no request), or
    /// the cache is full.
    fn claim<'a>(&'a self, key: &'a str) -> Result<Claim<'a>, Verdict> {
        let now = self.membership.clock.now_millis();
        let mut state = lock(&self.state);
        if state.running.contains(key) {
            return Err(Verdict::Declined(Declined::InFlight));
        }
        match state.judged.get(key) {
            Some((Judged::Gone, until)) if now < *until => return Err(Verdict::Gone),
            Some((Judged::Declined, until)) if now < *until => {
                return Err(Verdict::Declined(Declined::RecentlyDeclined));
            }
            _ => {}
        }
        state.judged.retain(|_, (_, until)| now < *until);
        if state.judged.len().saturating_add(state.running.len())
            >= self.membership.config.max_members
        {
            return Err(Verdict::Declined(Declined::Crowded));
        }
        // ALLOC: one key a revocation running, at most the peers refused at once.
        state.running.insert(key.to_owned());
        Ok(Claim {
            state: &self.state,
            key,
        })
    }

    fn decide(
        &self,
        node_id: &str,
        ephemeral_id: &str,
        address: SocketAddr,
        first_refused_at_millis: i64,
    ) -> Verdict {
        let membership = &self.membership;
        let Ok(lease_key) = membership.lease_key(node_id) else {
            return Verdict::Declined(Declined::Store);
        };
        // ALLOC: two lease buffers a revocation, MAX_LEASE_BYTES each.
        let (mut read, mut write) = (vec![0u8; MAX_LEASE_BYTES], vec![0u8; MAX_LEASE_BYTES]);
        let (generation, lease) =
            match membership.read_lease(&lease_key, &mut read, super::LeaseRead::Revoke) {
                Ok(Some(found)) => found,
                Ok(None) => return Verdict::Gone,
                Err(_) => return Verdict::Declined(Declined::Store),
            };
        let now = membership.clock.now_millis();
        if lease.revoked || lease.ephemeral_id != ephemeral_id || lease.is_expired_at(now) {
            return Verdict::Gone;
        }
        if lease.address.parse::<SocketAddr>().ok() != Some(address) {
            return Verdict::Declined(Declined::AnotherAddress);
        }
        let renewed_at = lease.renewed_at_millis(membership.config.ttl_millis);
        let settle = MIN_RENEWED_AGO_MILLIS.saturating_add(membership.skew_margin_millis());
        if now.saturating_sub(renewed_at) < settle {
            return Verdict::Declined(Declined::RenewedRecently);
        }
        // At most 500 ms, whatever clock the caller's timestamp came from.
        let wait = first_refused_at_millis
            .saturating_add(CONFIRM_AFTER_MILLIS)
            .saturating_sub(now)
            .min(CONFIRM_AFTER_MILLIS);
        if wait > 0 {
            membership
                .clock
                .pause(Duration::from_millis(wait.unsigned_abs()));
        }
        if !self.probe.refused(address) {
            return Verdict::Declined(Declined::Answered);
        }
        let mut revoked = lease;
        revoked.revoked = true;
        let Ok(len) = revoked.write(&mut write) else {
            return Verdict::Declined(Declined::Store);
        };
        match membership.store.swap_register(
            &lease_key,
            generation,
            write.get(..len).unwrap_or_default(),
        ) {
            Ok(SwapOutcome::Applied(_)) => Verdict::Revoked,
            // Renewed, or revoked by another node: one read tells which.
            Ok(SwapOutcome::Conflict(_)) => {
                match membership.read_lease(&lease_key, &mut read, super::LeaseRead::Revoke) {
                    Ok(Some((_, now_held))) if !now_held.revoked => {
                        Verdict::Declined(Declined::Renewed)
                    }
                    Ok(_) => Verdict::Gone,
                    Err(_) => Verdict::Declined(Declined::Store),
                }
            }
            Err(_) => Verdict::Declined(Declined::Store),
        }
    }
}
