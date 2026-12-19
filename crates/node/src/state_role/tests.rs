//! A group of three over the real signed transport and real directories
//! (docs/specs/ebs-state-role AC-23 to AC-25).

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::state::StateStore;
use oss_blob::state::conformance::{check, check_shared, check_size_bound};
use oss_state::fsdisk::FsDisk;
use oss_state::host::{Host, Settings};
use oss_state::{Config, NodeId};
use oss_transport::actions::state::{ACTIONS, BACKUP_ACTION, CALL_ACTION, REPLICA_ACTION};
use oss_transport::auth::{AuthConfig, Authenticator, Guarded, SecretSource, Secrets, identity};
use oss_transport::client::{Client, ClientConfig};
use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::server::{Handlers, Lane, Server, ServerConfig};
use oss_transport::version::WireVersion;

use super::children::{ChildSettings, ChildStarter};
use super::groups::GroupSet;
use super::handlers::ServiceSlot;
use super::*;
use idle::Timing;

const GROUP: u64 = 7;

struct Secret;

impl SecretSource for Secret {
    fn secrets(&self) -> Option<Arc<Secrets>> {
        Some(Arc::new(Secrets {
            generation: 1,
            current: "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff".to_owned(),
            previous: None,
            rotated_at_millis: 0,
        }))
    }

    fn refresh(&self) {}
}

fn budget() -> oss_mem::MemoryBudget {
    oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(256 << 20)
            .with_pool(oss_mem::Pool::Transport, 256 << 20)
            .expect("pool"),
    )
}

fn auth(who: &str) -> Arc<Authenticator> {
    Arc::new(Authenticator::new(
        AuthConfig {
            identity: who.to_owned(),
            window_millis: 60_000,
            replay_capacity: 100_000,
        },
        Arc::new(Secret),
        // The wall clock: a frozen one never expires a nonce, and fills the replay cache.
        Arc::new(oss_cluster::placement::now_millis),
    ))
}

type Addresses = Arc<Mutex<Vec<Option<SocketAddr>>>>;

struct Member {
    _server: Server,
    slot: Arc<ServiceSlot>,
    outbound: Option<Arc<ReplicaOutbound>>,
    dir: PathBuf,
    groups: Arc<GroupSet>,
    starter: Option<Arc<ChildStarter>>,
}

struct Cluster {
    members: Vec<Member>,
    names: Vec<(NodeId, String)>,
    addresses: Addresses,
    settings: Settings,
    cap: usize,
    // Idle ticks before a data group goes quiet; 0 never.
    quiet: u32,
    timing: Timing,
}

fn describe(node_id: &str, ephemeral_id: &str, bound: SocketAddr) -> DiscoveryNode {
    let ip = bound.ip();
    DiscoveryNode {
        name: node_id.to_owned(),
        id: node_id.to_owned(),
        ephemeral_id: ephemeral_id.to_owned(),
        host_name: ip.to_string(),
        host_address: ip.to_string(),
        address: TransportAddress {
            ip,
            host: ip.to_string(),
            port: i32::from(bound.port()),
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: vec![NodeRole::data()],
        version: WireVersion::SHELL,
    }
}

fn node_name(i: usize) -> String {
    format!("n{i}")
}

// The three voters' node names.
fn node_names() -> Vec<String> {
    (0..3).map(node_name).collect()
}

fn lease_of(addresses: &Addresses) -> Box<LeaseOf> {
    let addresses = Arc::clone(addresses);
    Box::new(move |node: &str| {
        let i: usize = node.strip_prefix('n')?.parse().ok()?;
        let address = (*addresses.lock().ok()?.get(i)?)?;
        Some(PeerProcess {
            node_id: node.to_owned(),
            ephemeral_id: format!("e{i}"),
            address,
            zone: None,
        })
    })
}

fn link(addresses: &Addresses, who: &str) -> Arc<dyn Peer> {
    Arc::new(idle::Counted(TransportLink::new(
        Arc::new(Client::new(ClientConfig::default(), budget())),
        auth(who),
        lease_of(addresses),
    )))
}

impl Cluster {
    fn new(tag: &str, settings: Settings) -> Self {
        Self::with_spares(tag, settings, 0)
    }

    // Three voters running and `spares` more servers bound, not started.
    fn with_spares(tag: &str, settings: Settings, spares: usize) -> Self {
        Self::build(
            tag,
            settings,
            spares,
            Config::default().max_bytes,
            Timing::default(),
        )
    }

    // Three voters whose registers fill up at `cap` bytes.
    fn with_cap(tag: &str, settings: Settings, cap: usize) -> Self {
        Self::build(tag, settings, 0, cap, Timing::default())
    }

    fn build(tag: &str, settings: Settings, spares: usize, cap: usize, timing: Timing) -> Self {
        let total = 3_usize.saturating_add(spares);
        let root =
            std::env::temp_dir().join(format!("oss-state-role-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let addresses: Addresses = Arc::new(Mutex::new(vec![None; total]));
        let names: Vec<(NodeId, String)> = (0..3).map(|i| (i as NodeId, node_name(i))).collect();
        let mut members = Vec::new();
        for i in 0..total {
            let slot = Arc::new(ServiceSlot::default());
            let at = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
            let mut config =
                ServerConfig::new(describe(&node_name(i), &format!("e{i}"), at), "c", 4);
            let lane = |action: &str, workers| Lane {
                actions: vec![action.to_owned()],
                workers,
                queue: timing.replica_queue,
                header: None,
            };
            config.lanes = vec![
                lane(REPLICA_ACTION, timing.replica_workers),
                lane(CALL_ACTION, 8),
            ];
            let me = auth(&identity(&node_name(i), &format!("e{i}")));
            let m = Members {
                group: GROUP,
                voters: names.clone(),
                learned: slot.learned(),
            };
            let groups = GroupSet::single(GROUP, Some(m), Arc::clone(&slot));
            let mut handlers = Handlers::new();
            handlers.insert(
                REPLICA_ACTION.to_owned(),
                Arc::new(Guarded::redelivery_safe(
                    Arc::clone(&me),
                    ReplicaHandler::over(Arc::clone(&groups)),
                )),
            );
            handlers.insert(
                CALL_ACTION.to_owned(),
                Arc::new(Guarded::new(
                    me,
                    CallHandler::over(Arc::clone(&groups), Duration::from_secs(8)),
                )),
            );
            handlers.insert(
                BACKUP_ACTION.to_owned(),
                Arc::new(Guarded::new(
                    auth(&identity(&node_name(i), &format!("e{i}"))),
                    super::BackupHandler::new(groups.exporter(), Arc::clone(&groups), node_names()),
                )),
            );
            assert_eq!(handlers.len(), ACTIONS.len().saturating_add(1));
            let server = Server::bind(at, config, budget(), handlers).expect("bind");
            addresses.lock().expect("addresses")[i] = Some(server.address());
            members.push(Member {
                _server: server,
                slot,
                outbound: None,
                dir: root.join(format!("r{i}")),
                groups,
                starter: None,
            });
        }
        let mut cluster = Self {
            members,
            names,
            addresses,
            settings,
            cap,
            quiet: 0,
            timing,
        };
        for i in 0..3 {
            cluster.start(i);
        }
        cluster
    }

    // Starts a server with no configuration: the leader and seeds teach it.
    fn start_joiner(&mut self, i: usize) {
        self.start_with(i, Vec::new());
    }

    fn start(&mut self, i: usize) {
        let voters: Vec<NodeId> = self.names.iter().map(|(id, _)| *id).collect();
        self.start_with(i, voters);
    }

    fn start_with(&mut self, i: usize, voters: Vec<NodeId>) {
        let cfg = Config {
            seed: 100_u64.saturating_add(i as u64),
            election_ticks: self.timing.election,
            heartbeat_ticks: self.timing.heartbeat,
            max_bytes: self.cap,
            quiesce_ticks: self.quiet,
            ..Config::default()
        };
        let disk = FsDisk::open(&self.members[i].dir).expect("disk");
        let (disk, clock) = super::watched(disk);
        let host = Host::open(i as NodeId, voters, cfg, self.settings.clone(), disk).expect("host");
        let peers: Vec<(NodeId, String)> = self
            .names
            .iter()
            .filter(|(id, _)| *id != i as NodeId)
            .cloned()
            .collect();
        let outbound = ReplicaOutbound::start(
            GROUP,
            peers,
            link(&self.addresses, &identity(&node_name(i), &format!("e{i}"))),
            Duration::from_secs(10),
            256,
            self.members[i].slot.learned(),
        )
        .expect("outbound");
        let service = Service::start(
            host,
            Arc::clone(&outbound) as Arc<dyn Outbound>,
            ServiceSettings {
                tick: self.timing.tick,
                stall: self.timing.stall,
                disk_clock: Some(clock),
                ..ServiceSettings::default()
            },
        )
        .expect("service");
        let starter = ChildStarter::new(
            Arc::clone(&self.members[i].groups),
            link(&self.addresses, &identity(&node_name(i), &format!("e{i}"))),
            ChildSettings {
                dir: self.members[i].dir.clone(),
                me: i as NodeId,
                node_id: node_name(i),
                names: self.names.clone(),
                config: Config {
                    election_ticks: self.timing.election,
                    heartbeat_ticks: self.timing.heartbeat,
                    quiesce_ticks: self.quiet,
                    ..Config::default()
                },
                host: self.settings.clone(),
                service: ServiceSettings {
                    tick: self.timing.tick,
                    stall: self.timing.stall,
                    ..ServiceSettings::default()
                },
                wire_timeout: Duration::from_secs(10),
                lane_cap: 256,
                max_groups: self.timing.max_groups,
            },
        );
        outbound.set_splits(Arc::clone(&starter) as _);
        self.members[i].groups.set_joiner(Arc::clone(&starter) as _);
        self.members[i].groups.set_first_range(GROUP);
        starter.set_roots(Arc::new(super::RootsOver::new(Arc::new(
            oss_state::ranges::RangeStore::new(super::NodeGroups::new(
                self.names.clone(),
                link(&self.addresses, &identity(&node_name(i), &format!("e{i}"))),
                ClientSettings::default(),
            )),
        ))));
        self.members[i].starter = Some(starter);
        self.members[i].outbound = Some(outbound);
        self.members[i].slot.set(Arc::new(service));
    }

    // Stops a member's replica; its server keeps answering "starting".
    fn stop(&mut self, i: usize) {
        if let Some(service) = self.members[i].slot.clear() {
            service.stop();
        }
        if let Some(out) = self.members[i].outbound.take() {
            out.stop();
        }
        if let Some(starter) = self.members[i].starter.take() {
            starter.stop();
        }
    }

    fn status(&self, i: usize) -> Option<Status> {
        self.members[i].slot.get().map(|s| s.status())
    }

    fn leader(&self) -> Option<usize> {
        (0..self.members.len()).find(|i| self.status(*i).is_some_and(|s| s.leader))
    }

    fn wait(&self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let until = Instant::now().checked_add(Duration::from_secs(20)).unwrap();
        while Instant::now() < until {
            if done(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("timed out waiting for {what}");
    }

    fn client(&self) -> oss_state::store::GroupStore<Group> {
        let settings = ClientSettings {
            deadline: Duration::from_secs(20),
            attempt: Duration::from_secs(10),
            ..ClientSettings::default()
        };
        GroupClient::open(
            GROUP,
            self.names.clone(),
            link(&self.addresses, &identity("client", "ec")),
            settings,
        )
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        for i in 0..self.members.len() {
            self.stop(i);
        }
        for m in &self.members {
            let _ = std::fs::remove_dir_all(&m.dir);
        }
    }
}

fn settings() -> Settings {
    Settings {
        snapshot_every: 12,
        snapshot_log_bytes: oss_state::host::SNAPSHOT_LOG_BYTES,
        snapshot_chunk: 300,
        segment_bytes: 4_096,
    }
}

#[test]
fn the_register_seam_conformance_kit_passes_over_the_real_transport() {
    let cluster = Cluster::new("kit", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = cluster.client();
    check(&store, "conf/").unwrap();
    check_shared(&store, &store, "conf2/").unwrap();
    check_size_bound(&store, "conf3/").unwrap();
    // The feed over the transport: what the kit wrote is in it, in order.
    let (events, token) = store.changes(0, "conf/", 10_000).unwrap().expect("kept");
    assert!(!events.is_empty());
    assert!(events.windows(2).all(|w| w[0].index < w[1].index));
    assert!(events.iter().all(|c| c.key.starts_with("conf/")));
    let (more, _) = store.changes(token, "conf/", 10).unwrap().expect("kept");
    assert_eq!(store.head().unwrap(), token);
    assert!(more.is_empty());
}

#[test]
fn a_new_leader_is_elected_when_the_leader_stops_and_a_restarted_member_catches_up_by_snapshot() {
    let mut cluster = Cluster::new("failover", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = cluster.client();
    for i in 0..5 {
        store.create(&format!("a/{i}"), b"v").unwrap();
    }
    let old = cluster.leader().unwrap();
    cluster.stop(old);
    cluster.wait("another leader", |c| c.leader().is_some_and(|l| l != old));
    // Enough writes that the others snapshot and cut their logs.
    for i in 0..60 {
        store.create(&format!("b/{i:03}"), &[i as u8; 40]).unwrap();
    }
    let leader = cluster.leader().unwrap();
    cluster.wait("a snapshot", |c| {
        c.status(leader).is_some_and(|s| s.snapshot > 0)
    });
    cluster.start(old);
    cluster.wait("the restarted member to catch up", |c| {
        let lead = c.status(leader).map_or(0, |s| s.applied);
        c.status(old).is_some_and(|s| s.applied >= lead && lead > 0)
    });
    // Everything written is still there.
    let mut buf = [0u8; 64];
    for i in 0..5 {
        assert!(store.read(&format!("a/{i}"), &mut buf).unwrap().is_some());
    }
    let mut seen = 0;
    // LIST: a loopback group; no store request.
    store.list("b/", None, 100, &mut |_, _| seen += 1).unwrap();
    assert_eq!(seen, 60);
}

#[test]
fn a_stranger_and_a_wrong_group_are_refused_and_a_dead_group_is_an_error() {
    let mut cluster = Cluster::new("refuse", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let peer = link(&cluster.addresses, &identity("client", "ec"));
    // A client is not a voter: a replica message from it is refused.
    let frame = oss_transport::actions::state::StateFrame {
        group: GROUP,
        body: vec![2, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        ..Default::default()
    };
    assert!(
        peer.call("n0", REPLICA_ACTION, &frame, Duration::from_secs(2))
            .is_err()
    );
    // Another group's call is refused too.
    let other = oss_transport::actions::state::StateFrame {
        group: GROUP + 1,
        ..frame.clone()
    };
    assert!(
        peer.call("n0", CALL_ACTION, &other, Duration::from_secs(2))
            .is_err()
    );
    // With every member down a call is an error within the deadline.
    for i in 0..3 {
        cluster.stop(i);
    }
    let store = GroupClient::open(
        GROUP,
        cluster.names.clone(),
        link(&cluster.addresses, &identity("client", "ec")),
        ClientSettings {
            deadline: Duration::from_millis(600),
            ..ClientSettings::default()
        },
    );
    let started = Instant::now();
    assert!(store.create("x", b"v").is_err());
    assert!(started.elapsed() < Duration::from_secs(3));
}

mod backup;
mod backup_placed;
mod breaker;
mod churn;
mod idle;
mod members;
mod placed;
mod plugins;
mod pool;
mod quiet;
mod replace;
mod split;
mod watch;
