//! A pull over a real socket: the view crosses the wire compressed.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_blob::{BlobStore, Emulator};
use oss_cluster::lease::{LeaseConfig, SystemClock};
use oss_transport::auth::{AuthConfig, Guarded, SecretSource, Secrets};
use oss_transport::client::{ClientConfig, ExchangeTap};
use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::server::{Handlers, Server, ServerConfig};

use super::*;

const SECRET: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const MEMBERS: usize = 100;

struct Secret;

impl SecretSource for Secret {
    fn secrets(&self) -> Option<Arc<Secrets>> {
        Some(Arc::new(Secrets {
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
        AuthConfig {
            identity: who.to_owned(),
            window_millis: 60_000,
            replay_capacity: 64,
        },
        Arc::new(Secret),
        Arc::new(oss_cluster::placement::now_millis),
    ))
}

fn budget() -> oss_mem::MemoryBudget {
    let config = oss_mem::BudgetConfig::new(64 << 20)
        .with_pool(oss_mem::Pool::Transport, 64 << 20)
        .expect("fits");
    oss_mem::MemoryBudget::new(&config)
}

fn membership() -> Arc<Membership> {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 24, 1));
    Arc::new(
        Membership::new(
            store,
            "d/",
            Arc::new(SystemClock),
            LeaseConfig {
                ttl_millis: 60_000,
                max_members: 2 * MEMBERS,
                conditional_deletes: false,
            },
        )
        .expect("membership"),
    )
}

/// A lease shaped like a booted node's: random-looking ids, roles, a zone
/// and load counts.
fn member(i: usize) -> NodeLease {
    let id = format!(
        "{:022x}",
        (i as u128).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c)
    );
    let process = format!(
        "{:022x}",
        (i as u128).wrapping_mul(0xc2b2_ae3d_27d4_eb4f_1657)
    );
    let mut lease = NodeLease::new(&id, &process, &format!("10.1.0.{}:9300", i % 250), 0);
    lease.name = Some(format!("node-{i}"));
    lease.version = Some("3.3.0".to_owned());
    lease.set_roles(["data", "ingest", "search", "write"].map(str::to_owned));
    lease.set_zone(Some("a".to_owned()));
    lease.held = i32::try_from(i).unwrap_or(0);
    lease.cap = 1000;
    lease
}

/// The answer frames' bytes for the view action, as the asker's client counts them.
#[derive(Default)]
struct Received(AtomicU64, Mutex<Vec<String>>);

impl ExchangeTap for Received {
    fn sent(&self, _zone: Option<&str>, _action: &str, _bytes: u64) {}

    fn received(&self, _zone: Option<&str>, action: &str, bytes: u64) {
        if action == VIEW_ACTION {
            self.0.fetch_add(bytes, Ordering::Relaxed);
        }
        self.1.lock().expect("actions").push(action.to_owned());
    }
}

fn serve(id: &str, process: &str, handler: ViewHandler) -> Server {
    let mut handlers: Handlers = std::collections::HashMap::new();
    handlers.insert(
        VIEW_ACTION.into(),
        Arc::new(Guarded::new(auth(&identity(id, process)), handler)),
    );
    let node = DiscoveryNode {
        name: id.into(),
        id: id.into(),
        ephemeral_id: process.into(),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: "127.0.0.1".parse().expect("ip"),
            host: "127.0.0.1".into(),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: vec![NodeRole::data()],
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
fn a_pulled_view_crosses_the_wire_compressed_and_reads_back_whole() {
    let giver = membership();
    for i in 0..MEMBERS {
        giver.renew(&member(i)).expect("renew");
    }
    giver.refresh().expect("refresh");
    let server = serve("n0", "e0", ViewHandler(Arc::clone(&giver)));
    let plain = {
        let view = giver.export_view().expect("view");
        let mut scratch = vec![0u8; oss_format::MAX_LEASE_BYTES];
        let mut message = Vec::new();
        ViewResponse {
            age_millis: view.age_millis,
            index_generation: view.index_generation,
            live: encode(&view.live, &mut scratch),
            dead: encode(&view.dead, &mut scratch),
        }
        .write(&mut Output::new(&mut message, 1 << 24))
        .expect("encodes");
        message.len()
    };

    let asker = membership();
    let mut near = NodeLease::new("n0", "e0", &server.address().to_string(), 0);
    near.set_zone(Some("a".to_owned()));
    asker.renew(&near).expect("renew");
    let mut me = NodeLease::new("me", "e-me", "127.0.0.1:1", 0);
    me.set_zone(Some("a".to_owned()));
    asker.renew(&me).expect("renew");
    asker.refresh().expect("refresh");
    let client = Arc::new(Client::new(ClientConfig::default(), budget()));
    let tap = Arc::new(Received::default());
    assert!(client.set_tap(Arc::clone(&tap) as Arc<dyn ExchangeTap>));
    let source = TransportViewSource::new(
        client,
        auth(&identity("me", "e-me")),
        Arc::clone(&asker),
        "me",
        Duration::from_secs(5),
    );

    let view = source.pull(1).expect("the peer answers");
    assert_eq!(view.live.len(), MEMBERS, "every member reads back");
    let seventh = member(7);
    assert!(
        view.live.iter().any(|l| l.node_id == seventh.node_id
            && l.name == seventh.name
            && l.held == 7
            && l.roles() == seventh.roles()),
        "a lease reads back whole"
    );
    let wire = tap.0.load(Ordering::Relaxed);
    assert!(
        wire > 0,
        "the answer was counted: {:?}",
        tap.1.lock().expect("actions")
    );
    let wire = usize::try_from(wire).expect("fits");
    assert!(
        wire.saturating_mul(3) < plain,
        "{wire} bytes on the wire for a {plain}-byte view: under a third"
    );
}

#[test]
#[ignore = "a measurement: run with --ignored --nocapture in release"]
fn measure_answering_and_deflating_views() {
    for members in [100, 400, 4096] {
        let giver = Arc::new(
            Membership::new(
                Arc::new(Emulator::new(1 << 26, 1)),
                "d/",
                Arc::new(SystemClock),
                LeaseConfig {
                    ttl_millis: 600_000,
                    max_members: members,
                    conditional_deletes: false,
                },
            )
            .expect("membership"),
        );
        for i in 0..members {
            giver.renew(&member(i)).expect("renew");
        }
        giver.refresh().expect("refresh");
        let handler = ViewHandler(Arc::clone(&giver));
        let variable = oss_transport::frame::VariableHeader::default();
        let request = oss_transport::server::Request {
            action: VIEW_ACTION,
            variable: &variable,
            message: &[],
            version: oss_transport::version::WireVersion::SHELL,
        };
        let rounds = 20u32;
        let (mut answer, mut deflate) = (Duration::ZERO, Duration::ZERO);
        let (mut plain, mut packed) = (0, 0);
        for _ in 0..rounds {
            let start = Instant::now();
            let mut message = Vec::new();
            handler
                .handle(&request, &mut Output::new(&mut message, 1 << 26))
                .expect("answers");
            let answered = Instant::now();
            let deflated = oss_transport::frame::deflate(&message);
            deflate += answered.elapsed();
            answer += answered.duration_since(start);
            (plain, packed) = (message.len(), deflated.len());
        }
        println!(
            "members={members} view={plain} B deflated={packed} B answer={:?} deflate={:?} a pull",
            answer / rounds,
            deflate / rounds
        );
    }
}
