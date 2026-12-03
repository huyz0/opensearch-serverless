//! One round of a watcher's pings (spec `docs/specs/lease-heartbeat`): ping
//! the nodes this node watches, note who answered, and name who has been
//! silent too long. It writes nothing; a verdict is another step.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_cluster::lease::Membership;
use oss_cluster::lease::heartbeat::{Mode, Tracker, answers_heartbeats, watchers};
use oss_format::NodeLease;
use oss_transport::actions::lease::{HEARTBEAT_ACTION, HeartbeatAck, HeartbeatRequest};
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, Client, PeerId};
use oss_transport::stream::{Input, Output};
use oss_types::settings::Source;

use crate::boot::renew::Renewal;

/// How long one ping waits for its ack.
pub(super) const PING_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a watched node may stay silent before it is suspect.
pub(super) const SUSPECT_AFTER: Duration = Duration::from_secs(15);

/// How often a watcher pings.
const PING_EVERY: Duration = Duration::from_secs(5);

/// The largest ping message.
const MAX_PING_BYTES: usize = 256;

/// Sends one ping and gives the ack, or `None` for no answer.
pub trait Ping: Send + Sync {
    /// Pings the process `lease` names.
    fn ping(&self, lease: &NodeLease) -> Option<HeartbeatAck>;
}

/// Pings over the transport, signed as every lease action is.
pub(super) struct Wire {
    pub(super) client: Arc<Client>,
    pub(super) auth: Arc<Authenticator>,
    pub(super) node_id: String,
}

impl Ping for Wire {
    fn ping(&self, lease: &NodeLease) -> Option<HeartbeatAck> {
        let address: SocketAddr = lease.address.parse().ok()?;
        // ALLOC: one ping message, at most MAX_PING_BYTES.
        let mut message = Vec::new();
        HeartbeatRequest {
            // ALLOC: this node's id and the pinged process's id, a message.
            from: self.node_id.clone(),
            ephemeral_id: lease.ephemeral_id.clone(),
        }
        .write(&mut Output::new(&mut message, MAX_PING_BYTES))
        .ok()?;
        let mac = self.auth.sign(
            HEARTBEAT_ACTION,
            &message,
            &identity(&lease.node_id, &lease.ephemeral_id),
            &[],
        )?;
        // ALLOC: the MAC header, one entry.
        let headers = [(MAC_HEADER.to_owned(), mac)];
        let peer = PeerId {
            address,
            // ALLOC: one ephemeral id a call.
            ephemeral_id: Some(lease.ephemeral_id.clone()),
        };
        let call = Call {
            action: HEARTBEAT_ACTION,
            headers: &headers,
            compress: false,
            deadline: Instant::now().checked_add(PING_TIMEOUT)?,
        };
        let answer = self
            .client
            .call(&peer, call, |out| out.bytes(&message))
            .ok()?;
        HeartbeatAck::read(&mut Input::new(answer.message())).ok()
    }
}

/// The watcher: who it watches and when each last answered.
pub struct Pinger<P> {
    ping: P,
    membership: Arc<Membership>,
    node_id: String,
    tracker: Mutex<Tracker>,
    origin: Instant,
}

impl<P: Ping> Pinger<P> {
    /// A watcher for `node_id` that holds at most `capacity` watched nodes.
    pub fn new(ping: P, membership: Arc<Membership>, node_id: &str, capacity: usize) -> Self {
        Self {
            ping,
            membership,
            // ALLOC: this node's id, once.
            node_id: node_id.to_owned(),
            tracker: Mutex::new(Tracker::new(capacity)),
            origin: Instant::now(),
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
        let targets: Vec<&NodeLease> = live
            .iter()
            .filter(|l| l.node_id != self.node_id && answers_heartbeats(l))
            .filter(|l| watchers(l, &live).contains(&self.node_id))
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

/// The heartbeat mode in force, put there from the cluster settings each
/// poll and read by the ping loop each round. A node that has not read the
/// setting is `Off`.
#[derive(Debug, Default)]
pub(in crate::boot) struct ModeCell(AtomicU8);

impl ModeCell {
    /// The mode in force.
    pub(in crate::boot) fn get(&self) -> Mode {
        match self.0.load(Ordering::Relaxed) {
            1 => Mode::Verdict,
            2 => Mode::Anchor,
            _ => Mode::Off,
        }
    }

    /// Puts the mode `source` names in force (`Off` when it names none). A
    /// value the setting refuses keeps the mode in force.
    pub(in crate::boot) fn apply(&self, source: &dyn Source) {
        match Mode::from_source(source) {
            Ok(mode) => self.0.store(mode as u8, Ordering::Relaxed),
            Err(why) => eprintln!(
                "cluster settings: {}; the heartbeat mode in force is kept",
                why.message
            ),
        }
    }
}

/// Starts the ping loop: a round every [`PING_EVERY`], which sends nothing
/// while the mode is `Off`. Suspects are not yet acted on.
pub(in crate::boot) fn start(
    membership: &Arc<Membership>,
    client: &Arc<Client>,
    auth: &Arc<Authenticator>,
    config: &crate::boot::NodeConfig,
    following: &crate::boot::follow::Following,
) -> Result<Renewal, crate::boot::BootError> {
    let capacity = oss_cluster::lease::heartbeat::WATCHERS.saturating_mul(crate::boot::MAX_MEMBERS);
    let wire = Wire {
        client: Arc::clone(client),
        auth: Arc::clone(auth),
        node_id: config.node_id.clone(), // ALLOC: this node's id, once.
    };
    let pinger = Pinger::new(wire, Arc::clone(membership), &config.node_id, capacity);
    let mode = following.heartbeat();
    Renewal::spawn_named("lease-heartbeat", PING_EVERY, move || {
        let _suspects = pinger.round(mode.get());
    })
    .map_err(|e| crate::boot::BootError::Cluster(format!("lease heartbeat thread: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_blob::{BlobStore, Emulator};
    use oss_cluster::lease::heartbeat::HEARTBEAT_ROLE;
    use oss_cluster::lease::{LeaseConfig, SystemClock};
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
        cell.apply(&named("verdict"));
        assert_eq!(cell.get(), Mode::Verdict);
        cell.apply(&named("anchor"));
        assert_eq!(cell.get(), Mode::Anchor);
        cell.apply(&named("maybe"));
        assert_eq!(cell.get(), Mode::Anchor, "a bad word keeps the mode");
        cell.apply(&BTreeMap::new());
        assert_eq!(cell.get(), Mode::Off, "removed means the default");
    }

    const SECRET: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    struct Secret;

    impl oss_transport::auth::SecretSource for Secret {
        fn secrets(&self) -> Option<Arc<oss_transport::auth::Secrets>> {
            Some(Arc::new(oss_transport::auth::Secrets {
                generation: 1,
                current: SECRET.to_owned(),
                previous: None,
                rotated_at_millis: 0,
            }))
        }

        fn refresh(&self) {}
    }

    fn auth(who: &str) -> Arc<Authenticator> {
        Arc::new(Authenticator::new(
            oss_transport::auth::AuthConfig {
                identity: who.to_owned(),
                window_millis: 60_000,
                replay_capacity: 64,
            },
            Arc::new(Secret),
            Arc::new(|| 1_000_000),
        ))
    }

    fn budget() -> oss_mem::MemoryBudget {
        let config = oss_mem::BudgetConfig::new(64 << 20)
            .with_pool(oss_mem::Pool::Transport, 64 << 20)
            .expect("fits");
        oss_mem::MemoryBudget::new(&config)
    }

    /// A node answering heartbeats over a real socket, enrolled as `n1`.
    fn served() -> oss_transport::server::Server {
        use oss_transport::node::{DiscoveryNode, TransportAddress};
        use oss_transport::server::{Handlers, Server, ServerConfig};
        let membership = fleet(1);
        let mut handlers: Handlers = std::collections::HashMap::new();
        handlers.insert(
            HEARTBEAT_ACTION.into(),
            Arc::new(oss_transport::auth::Guarded::new(
                auth(&identity("n0", "e")),
                super::super::HeartbeatHandler(membership),
            )),
        );
        let node = DiscoveryNode {
            name: "n0".into(),
            id: "n0".into(),
            ephemeral_id: "e".into(),
            host_name: "127.0.0.1".into(),
            host_address: "127.0.0.1".into(),
            address: TransportAddress {
                ip: "127.0.0.1".parse().expect("ip"),
                host: "127.0.0.1".into(),
                port: 9300,
            },
            stream_address: None,
            attributes: Vec::new(),
            roles: vec![oss_transport::node::NodeRole::data()],
            version: oss_transport::version::WireVersion::SHELL,
        };
        Server::bind(
            "127.0.0.1:0".parse().expect("addr"),
            ServerConfig::new(node, "cluster", 4),
            budget(),
            handlers,
        )
        .expect("binds")
    }

    #[test]
    fn a_ping_over_a_real_socket_is_signed_answered_and_names_the_process() {
        let server = served();
        let wire = Wire {
            client: Arc::new(Client::new(
                oss_transport::client::ClientConfig::default(),
                budget(),
            )),
            auth: auth("w"),
            node_id: "w".to_owned(),
        };
        let mut target = NodeLease::new("n0", "e", &server.address().to_string(), 0);
        let ack = wire.ping(&target).expect("answers");
        assert!(ack.same_process);
        target.ephemeral_id = "an-earlier-process".to_owned();
        // The server's guard names the process it is, so a ping for another is refused.
        assert!(wire.ping(&target).is_none_or(|a| !a.same_process));
        let gone = NodeLease::new("n0", "e", "127.0.0.1:1", 0);
        assert!(wire.ping(&gone).is_none(), "nothing listens there");
    }
}
