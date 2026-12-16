//! One round of a watcher's pings (spec `docs/specs/lease-heartbeat`): ping
//! the nodes this node watches, note who answered, and name who has been
//! silent too long. It writes nothing; a verdict is another step.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_cluster::lease::Membership;
use oss_cluster::lease::heartbeat::{Mode, Tracker, answers_heartbeats, watchers};
use oss_format::NodeLease;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;
use oss_types::settings::Source;

use crate::boot::renew::Renewal;

pub use super::wire::Ping;
use super::wire::Wire;

/// How long a watched node may stay silent before it is suspect.
pub const SUSPECT_AFTER: Duration = Duration::from_secs(15);

/// How often a watcher pings.
const PING_EVERY: Duration = Duration::from_secs(5);

/// The watcher: who it watches and when each last answered.
pub struct Pinger<P> {
    ping: P,
    membership: Arc<Membership>,
    node_id: String,
    tracker: Mutex<Tracker>,
    origin: Instant,
    /// The ids this node watches, for the fleet it was worked out for (a
    /// fingerprint of the live leases), so a round that finds the same fleet
    /// does not rank every node's watchers again.
    ring: Mutex<Option<(u64, Vec<String>)>>,
}

/// A fingerprint of what the ring depends on: who is live, in which zone,
/// and whether it answers heartbeats.
fn fingerprint(live: &[NodeLease]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for lease in live {
        let zone = lease.zone().unwrap_or("");
        for byte in lease
            .node_id
            .bytes()
            .chain([0])
            .chain(zone.bytes())
            .chain([u8::from(answers_heartbeats(lease))])
        {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

/// The ids of the nodes `me` watches among `live`: every node that answers
/// heartbeats and has `me` among its watchers.
fn watched_ids(live: &[NodeLease], me: &str) -> Vec<String> {
    live.iter()
        .filter(|l| l.node_id != me && answers_heartbeats(l))
        .filter(|l| watchers(l, live).iter().any(|w| w == me))
        .map(|l| l.node_id.clone()) // ALLOC: the nodes this node watches, a few.
        .collect() // ALLOC: as above.
}

impl<P: Ping> Pinger<P> {
    /// What the watcher pings with.
    pub fn pinger(&self) -> &P {
        &self.ping
    }

    /// A watcher for `node_id` that holds at most `capacity` watched nodes.
    pub fn new(ping: P, membership: Arc<Membership>, node_id: &str, capacity: usize) -> Self {
        Self {
            ping,
            membership,
            // ALLOC: this node's id, once.
            node_id: node_id.to_owned(),
            tracker: Mutex::new(Tracker::new(capacity)),
            origin: Instant::now(),
            ring: Mutex::new(None),
        }
    }

    /// Pings the nodes this node watches and gives the ids silent for more
    /// than [`SUSPECT_AFTER`]. In `Off` it sends nothing and gives none. A
    /// process that answers that it is not the one pinged is silent: the one
    /// the lease names is gone.
    pub fn round(&self, mode: Mode) -> Vec<String> {
        if mode == Mode::Off {
            return Vec::new();
        }
        let live: Vec<NodeLease> = self
            .membership
            .current()
            .iter()
            .filter(|l| !l.revoked)
            .cloned() // ALLOC: one lease a live node, at most max_members.
            .collect(); // ALLOC: one lease a live node, at most max_members.
        let print = fingerprint(&live);
        let watched = {
            let mut ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
            match ring.as_ref() {
                Some((seen, ids)) if *seen == print => ids.clone(), // ALLOC: a few ids.
                _ => {
                    let ids = watched_ids(&live, &self.node_id);
                    *ring = Some((print, ids.clone())); // ALLOC: a few ids.
                    ids
                }
            }
        };
        let targets: Vec<&NodeLease> = live
            .iter()
            .filter(|l| watched.contains(&l.node_id))
            .collect(); // ALLOC: the nodes this node watches, a few.
        let now = millis(self.origin.elapsed());
        // ALLOC: the watched ids, a few.
        let keep: Vec<String> = targets.iter().map(|l| l.node_id.clone()).collect();
        {
            let mut tracker = self.tracker.lock().unwrap_or_else(PoisonError::into_inner);
            tracker.retain(&keep);
            for id in &keep {
                tracker.watch(id, now);
            }
        }
        for lease in targets {
            if self.ping.ping(lease).is_some_and(|ack| ack.same_process) {
                let at = millis(self.origin.elapsed());
                self.tracker
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .ack(&lease.node_id, at);
            }
        }
        self.tracker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .suspects(millis(self.origin.elapsed()), millis(SUSPECT_AFTER))
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// The heartbeat mode in force, and whether a lost zone may be judged
/// (`serverless.lease.heartbeat.zone_verdict`), put there from the cluster
/// settings each poll and read by the ping loop each round. A node that has
/// not read the settings is `Off`.
#[derive(Debug, Default)]
pub(in crate::boot) struct ModeCell(AtomicU8, AtomicBool);

impl ModeCell {
    /// The mode in force.
    pub(in crate::boot) fn get(&self) -> Mode {
        match self.0.load(Ordering::Relaxed) {
            1 => Mode::Verdict,
            2 => Mode::Anchor,
            _ => Mode::Off,
        }
    }

    /// Whether the anchor is in force, so a verdict on one node needs no
    /// missed renewal.
    pub(in crate::boot) fn anchored(&self) -> bool {
        self.get() == Mode::Anchor
    }

    /// Whether a verdict may judge a lost zone.
    pub(in crate::boot) fn zones(&self) -> bool {
        self.1.load(Ordering::Relaxed)
    }

    /// Puts the mode `source` names in force (the default when it names none). A
    /// value the setting refuses keeps the mode in force.
    pub(in crate::boot) fn apply(&self, source: &dyn Source) {
        match Mode::from_source(source) {
            Ok(mode) => self.0.store(mode as u8, Ordering::Relaxed),
            Err(why) => oss_obs::warn!(
                "cluster setting refused, the heartbeat mode in force is kept",
                why = &why.message
            ),
        }
        match oss_cluster::lease::early_revoke::ZONE_VERDICT.get(source) {
            Ok(on) => self.1.store(on, Ordering::Relaxed),
            Err(why) => oss_obs::warn!(
                "cluster setting refused, the zone verdict in force is kept",
                why = &why.message
            ),
        }
    }
}

/// Starts the ping loop (a round every [`PING_EVERY`], which sends nothing
/// while the mode is `Off`) and a verdict loop beside it: judging a suspect
/// takes several timeouts, and pings must not wait for it.
pub(in crate::boot) fn start(
    membership: &Arc<Membership>,
    client: &Arc<Client>,
    auth: &Arc<Authenticator>,
    (config, following, assembled): (
        &crate::boot::NodeConfig,
        &crate::boot::follow::Following,
        &crate::assemble::Assembled,
    ),
) -> Result<Vec<Renewal>, crate::boot::BootError> {
    let capacity = oss_cluster::lease::heartbeat::WATCHERS.saturating_mul(membership.max_members());
    let pinger = Pinger::new(
        Wire::new(client, auth, &config.node_id),
        Arc::clone(membership),
        &config.node_id,
        capacity,
    );
    let mode = following.heartbeat();
    let zones = Arc::clone(&mode);
    // Counted into the node's cost section, which boot sets before this.
    let cost = assembled.cost.get();
    cost.inspect(|c| c.set_lease_reads(membership));
    let counts = cost.map(|c| c.heartbeat()).unwrap_or_default();
    let judge = super::decide::Judge::new(Arc::clone(membership)).with_counts(counts);
    let judging = Wire::new(client, auth, &config.node_id);
    let node_id = config.node_id.clone(); // ALLOC: this node's id, once.
    // The suspects of the latest round, at most the watched nodes.
    let suspects = Arc::new(Mutex::new(Vec::<String>::new()));
    let named = Arc::clone(&suspects);
    let thread =
        |e: std::io::Error| crate::boot::BootError::Cluster(format!("lease heartbeat thread: {e}"));
    let stamping = Arc::clone(membership);
    let pinging = Renewal::spawn_named("lease-heartbeat", PING_EVERY, move || {
        super::anchor::apply(&stamping, mode.get());
        let found = pinger.round(mode.get());
        *named.lock().unwrap_or_else(PoisonError::into_inner) = found;
    })
    .map_err(thread)?;
    let verdicts = Renewal::spawn_named("lease-verdict", PING_EVERY, move || {
        let taken = std::mem::take(&mut *suspects.lock().unwrap_or_else(PoisonError::into_inner));
        judge.act(&judging, &node_id, &taken, zones.zones(), zones.anchored());
    })
    .map_err(thread)?;
    Ok(vec![pinging, verdicts])
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_blob::{BlobStore, Emulator};
    use oss_cluster::lease::heartbeat::HEARTBEAT_ROLE;
    use oss_cluster::lease::{LeaseConfig, SystemClock};
    use oss_transport::actions::lease::HeartbeatAck;
    use std::collections::HashSet;

    /// Answers every node but those in `silent`; `restarted` answers as another process.
    #[derive(Default)]
    struct Fake {
        silent: Mutex<HashSet<String>>,
        restarted: Mutex<HashSet<String>>,
        pinged: Mutex<Vec<String>>,
    }

    impl Ping for Arc<Fake> {
        fn ping(&self, lease: &NodeLease) -> Option<HeartbeatAck> {
            self.pinged
                .lock()
                .expect("pinged")
                .push(lease.node_id.clone());
            if self.silent.lock().expect("silent").contains(&lease.node_id) {
                return None;
            }
            Some(HeartbeatAck {
                same_process: !self
                    .restarted
                    .lock()
                    .expect("restarted")
                    .contains(&lease.node_id),
                held: 0,
                cap: 0,
                in_use: 0,
                refused: 0,
                draining: false,
            })
        }
    }

    fn fleet(n: usize) -> Arc<Membership> {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let make = || {
            Arc::new(
                Membership::new(
                    Arc::clone(&store),
                    "d/",
                    Arc::new(SystemClock),
                    LeaseConfig {
                        ttl_millis: 60_000,
                        max_members: 16,
                        conditional_deletes: false,
                    },
                )
                .expect("membership"),
            )
        };
        let mut first = None;
        for i in 0..n {
            let m = make();
            let mut lease = NodeLease::new(
                &format!("n{i}"),
                "e",
                &format!("127.0.0.1:{}", 9300_usize.saturating_add(i)),
                0,
            );
            lease.set_roles(vec![HEARTBEAT_ROLE.to_owned()]);
            lease.set_zone(Some(if i % 2 == 0 { "a" } else { "b" }.to_owned()));
            m.renew(&lease).expect("renew");
            first = first.or(Some(m));
        }
        let m = first.expect("one node");
        m.refresh().expect("refresh");
        m
    }

    fn watcher(n: usize) -> (Pinger<Arc<Fake>>, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        (Pinger::new(Arc::clone(&fake), fleet(n), "n0", 16), fake)
    }

    #[test]
    fn off_sends_nothing_and_a_watcher_pings_only_the_nodes_it_watches() {
        let (pinger, fake) = watcher(8);
        assert!(pinger.round(Mode::Off).is_empty());
        assert!(
            fake.pinged.lock().expect("pinged").is_empty(),
            "off sends nothing"
        );
        assert!(pinger.round(Mode::Verdict).is_empty(), "everyone answers");
        let pinged = fake.pinged.lock().expect("pinged").clone();
        assert!(
            !pinged.is_empty() && pinged.len() < 7,
            "a few of the other 7: {pinged:?}"
        );
        assert!(!pinged.contains(&"n0".to_owned()), "never itself");
    }

    #[test]
    fn a_silent_node_or_a_restarted_process_is_suspect_only_after_the_bound() {
        let (pinger, fake) = watcher(8);
        assert!(pinger.round(Mode::Verdict).is_empty());
        let watched = fake.pinged.lock().expect("pinged").clone();
        let quiet = watched[0].clone();
        fake.silent.lock().expect("silent").insert(quiet.clone());
        assert!(
            pinger.round(Mode::Verdict).is_empty(),
            "silent but inside the bound"
        );
        // Push the clock past the bound instead of sleeping.
        let late = Pinger {
            origin: Instant::now()
                .checked_sub(SUSPECT_AFTER + Duration::from_secs(1))
                .expect("clock"),
            ..pinger
        };
        assert_eq!(late.round(Mode::Verdict), vec![quiet.clone()]);
    }

    #[test]
    fn a_process_that_answers_it_is_not_the_one_pinged_counts_as_silent() {
        let (pinger, fake) = watcher(8);
        pinger.round(Mode::Verdict);
        let watched = fake.pinged.lock().expect("pinged").clone();
        fake.restarted
            .lock()
            .expect("restarted")
            .insert(watched[0].clone());
        let late = Pinger {
            origin: Instant::now()
                .checked_sub(SUSPECT_AFTER + Duration::from_secs(1))
                .expect("clock"),
            ..pinger
        };
        assert_eq!(late.round(Mode::Verdict), vec![watched[0].clone()]);
    }

    #[test]
    fn the_mode_in_force_follows_the_setting_and_a_bad_word_keeps_it() {
        use std::collections::BTreeMap;
        let key = "serverless.lease.heartbeat";
        let named = |v: &str| BTreeMap::from([(key.to_owned(), v.to_owned())]);
        let cell = ModeCell::default();
        assert_eq!(cell.get(), Mode::Off, "unread is off");
        assert!(!cell.anchored());
        cell.apply(&named("verdict"));
        assert_eq!(cell.get(), Mode::Verdict);
        assert!(!cell.anchored(), "a verdict needs the lease's witness");
        cell.apply(&named("anchor"));
        assert_eq!(cell.get(), Mode::Anchor);
        assert!(cell.anchored());
        cell.apply(&named("maybe"));
        assert_eq!(cell.get(), Mode::Anchor, "a bad word keeps the mode");
        cell.apply(&BTreeMap::new());
        assert_eq!(cell.get(), Mode::Verdict, "removed means the default");
        assert!(cell.zones(), "and so is the zone verdict");
        cell.apply(&named("off"));
        assert_eq!(cell.get(), Mode::Off, "off is still a mode");
    }

    fn leases(n: usize) -> Vec<NodeLease> {
        (0..n)
            .map(|i| {
                let mut l = NodeLease::new(&format!("n{i}"), "e", "127.0.0.1:9300", 0);
                l.set_roles(vec![HEARTBEAT_ROLE.to_owned()]);
                l.set_zone(Some(["a", "b", "c"][i % 3].to_owned()));
                l
            })
            .collect()
    }

    #[test]
    fn the_fingerprint_changes_with_who_is_live_their_zone_and_the_handler_and_not_otherwise() {
        let base = leases(6);
        let print = fingerprint(&base);
        assert_eq!(
            print,
            fingerprint(&leases(6)),
            "same fleet, same fingerprint"
        );
        assert_ne!(print, fingerprint(&leases(7)), "a node joined");
        assert_ne!(print, fingerprint(&base[1..]), "a node left");
        let mut moved = leases(6);
        moved[2].set_zone(Some("z".to_owned()));
        assert_ne!(print, fingerprint(&moved), "a zone changed");
        let mut plain = leases(6);
        plain[2].set_roles(Vec::<String>::new());
        assert_ne!(
            print,
            fingerprint(&plain),
            "a node stopped answering heartbeats"
        );
        let mut restarted = leases(6);
        restarted[2].ephemeral_id = "other".to_owned();
        assert_eq!(
            print,
            fingerprint(&restarted),
            "the ring does not depend on the process"
        );
    }

    #[test]
    fn the_watched_ids_are_what_every_nodes_watchers_say_and_a_cached_round_pings_the_same() {
        let live = leases(20);
        let all: Vec<Vec<String>> = (0..20)
            .map(|i| watched_ids(&live, &format!("n{i}")))
            .collect();
        for target in &live {
            let mut watching: Vec<String> = (0..20)
                .filter(|i| all[*i].contains(&target.node_id))
                .map(|i| format!("n{i}"))
                .collect::<Vec<_>>();
            watching.sort();
            let mut expected = watchers(target, &live);
            expected.sort();
            assert_eq!(watching, expected, "{}", target.node_id);
        }
        let (pinger, fake) = watcher(8);
        pinger.round(Mode::Verdict);
        let first = fake.pinged.lock().expect("pinged").clone();
        fake.pinged.lock().expect("pinged").clear();
        pinger.round(Mode::Verdict);
        assert_eq!(
            first,
            *fake.pinged.lock().expect("pinged"),
            "the cached ring pings the same nodes"
        );
    }

    /// Provisional, sandbox: the cost of working out who a node watches, ranked
    /// afresh (a changed fleet) and read from the cache (an unchanged one).
    #[test]
    #[ignore = "a measurement, run with --release --ignored --nocapture"]
    fn measure_the_ring_cost() {
        for n in [100_usize, 400, 1000] {
            let live = leases(n);
            let t = Instant::now();
            let ids = watched_ids(&live, "n0");
            let ranked = t.elapsed();
            let t = Instant::now();
            let rounds = 1000_u32;
            for _ in 0..rounds {
                std::hint::black_box(fingerprint(&live));
            }
            let print = t.elapsed() / rounds;
            println!(
                "N={n}: rank {ranked:?} ({} watched), fingerprint {print:?} a round",
                ids.len()
            );
        }
    }
}
