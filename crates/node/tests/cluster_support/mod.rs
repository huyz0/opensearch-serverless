//! A rig for the cluster route tests: a server over the emulator with the
//! settings, cat, cluster state, health, info and resolve routes, a fake health source, and a metered call.

// Each test file uses part of the rig.
#![allow(dead_code)]

#[path = "../support/mod.rs"]
mod support;

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_coordinator::cluster::health::{HeadRead, IndexInput};
use oss_format::IndexRecord;
use oss_mem::MemoryBudget;
use oss_meta::{DeleteMode, DescriptorStore};
use oss_node::cat_route::{self, CatService};
use oss_node::cluster_route::{self, ClusterService};
use oss_node::health_route::{self, HealthService, HealthSource};
use oss_node::info_route::{self, InfoService};
use oss_node::nodes_route::{self, NodesService};
#[cfg(feature = "reader")]
use oss_node::resolve_route::{self, ResolveService};
use oss_rest::{Router, Server};

pub const BUF: usize = 1 << 16;

/// What the fake says: a node count, and what each index's heads said.
#[derive(Default)]
pub struct Fake {
    pub nodes: AtomicUsize,
    pub unreadable: AtomicBool,
    pub indices: Mutex<HashMap<String, IndexInput>>,
    pub members: Mutex<Vec<oss_format::NodeLease>>,
    /// What each index on node disks is, as leases say (docs/specs/ebs-health).
    pub ebs: Mutex<HashMap<String, oss_node::health_route::IndexEbs>>,
}

impl HealthSource for Fake {
    fn nodes(&self) -> Option<usize> {
        (!self.unreadable.load(Ordering::SeqCst)).then(|| self.nodes.load(Ordering::SeqCst))
    }

    fn index(&self, name: &str) -> IndexInput {
        self.indices
            .lock()
            .expect("lock")
            .get(name)
            .cloned()
            .unwrap_or(IndexInput::Missing)
    }

    fn index_ebs(&self, name: &str) -> (IndexInput, usize, oss_node::health_route::IndexEbs) {
        let ebs = self.ebs.lock().expect("lock").get(name).copied();
        (self.index(name), 0, ebs.unwrap_or_default())
    }

    fn members(&self) -> Option<Vec<oss_format::NodeLease>> {
        (!self.unreadable.load(Ordering::SeqCst))
            .then(|| self.members.lock().expect("lock").clone())
    }
}

pub struct Rig {
    pub server: Server,
    pub store: Arc<dyn BlobStore>,
    pub descriptors: DescriptorStore,
    pub fake: Arc<Fake>,
}

pub fn rig() -> Rig {
    rig_with(None)
}

/// The rig, its cluster state answers refused past `state_bytes` when given.
pub fn rig_with(state_bytes: Option<usize>) -> Rig {
    rig_with_options(state_bytes, None, None, None, None)
}

/// The rig with a plugin's loaded setting declarations.
pub fn rig_with_plugin_settings(
    settings: Arc<oss_node::plugin_gates::settings::PluginSettings>,
) -> Rig {
    rig_with_options(None, Some(settings), None, None, None)
}

/// A fixture whose shard listing reads through the supplied descriptor bound.
pub fn rig_with_list_record_bytes(bytes: usize) -> Rig {
    rig_with_options(None, None, Some(bytes), None, None)
}

/// The rig behind a security administrator gate, over `store` when given: `admin` says
/// whether the caller is the administrator.
pub fn rig_with_security_admin(admin: bool, store: Option<Arc<dyn BlobStore>>) -> Rig {
    let gate: oss_node::cluster_route::AdminGate = Box::new(move |_| {
        Ok((!admin).then(|| (403, r#"{"error":"not the administrator"}"#.to_owned())))
    });
    rig_with_options(None, None, None, Some(gate), store)
}

fn rig_with_options(
    state_bytes: Option<usize>,
    settings: Option<Arc<oss_node::plugin_gates::settings::PluginSettings>>,
    list_record_bytes: Option<usize>,
    gate: Option<oss_node::cluster_route::AdminGate>,
    store: Option<Arc<dyn BlobStore>>,
) -> Rig {
    let store: Arc<dyn BlobStore> = store.unwrap_or_else(|| Arc::new(Emulator::new(1 << 28, 5)));
    let fake = Arc::new(Fake::default());
    fake.nodes.store(3, Ordering::SeqCst);
    let names = || DescriptorStore::new(Arc::clone(&store), "", DeleteMode::Conditional);
    let cluster = ClusterService::new(
        &oss_node::meta_registers::MetaRegisters::default(),
        Arc::clone(&store),
        "",
        250,
    )
    .expect("cluster")
    .with_registry(oss_node::settings::registry().expect("registry"));
    let cluster = match settings {
        Some(settings) => cluster.with_plugin_settings(settings),
        None => cluster,
    };
    if let Some(gate) = gate {
        cluster.with_security_admin(gate, Box::new(|_| Ok(())));
    }
    let cluster = Arc::new(cluster);
    let cat = CatService::new(names().expect("names"));
    let cat = Arc::new(match list_record_bytes {
        Some(bytes) => cat.with_list_record_bytes(bytes),
        None => cat,
    });
    let health = Arc::new(HealthService::new(
        Arc::clone(&fake) as Arc<dyn HealthSource>,
        "test-cluster",
    ));
    let router = cluster_route::routes(Router::new(), cluster).expect("settings");
    #[cfg(feature = "coordinator")]
    let router = {
        let state = oss_node::cluster_state_route::ClusterStateService::new(
            Arc::clone(&cat),
            Arc::clone(&fake) as Arc<dyn HealthSource>,
            "test-cluster",
        );
        let state = match state_bytes {
            Some(bytes) => state.with_max_body(bytes),
            None => state,
        };
        oss_node::cluster_state_route::routes(router, Arc::new(state)).expect("cluster state")
    };
    #[cfg(not(feature = "coordinator"))]
    let _ = state_bytes;
    let router = cat_route::routes(router, cat).expect("cat");
    let router = health_route::routes(router, health).expect("health");
    let router =
        info_route::routes(router, Arc::new(InfoService::new("n1", "test-cluster"))).expect("info");
    let nodes = NodesService::new(
        Arc::clone(&fake) as Arc<dyn HealthSource>,
        "n1",
        "test-cluster",
        Some("0.0.0.0:9200".parse().expect("addr")),
    )
    .with_connections(router.connection_counters())
    .with_io(
        oss_node::nodes_route::io::NodeIo::default()
            .with_fs_path(std::env::temp_dir())
            .with_transport(Arc::new(|| oss_node::nodes_route::io::TransportCounts {
                server_open: 2,
                outbound: 3,
                rx_count: 11,
                rx_bytes: 1100,
                tx_count: 13,
                tx_bytes: 1300,
            })),
    );
    let router = nodes_route::routes(router, Arc::new(nodes)).expect("nodes");
    let router =
        oss_node::cat_node_route::routes(router, Arc::clone(&fake) as Arc<dyn HealthSource>, "n1")
            .expect("cat node tables");
    #[cfg(feature = "reader")]
    let router = resolve_route::routes(
        router,
        Arc::new(ResolveService::new(names().expect("names"))),
    )
    .expect("resolve");
    let server = Server::start(
        TcpListener::bind("127.0.0.1:0").expect("binds"),
        support::server_config(),
        router,
        &MemoryBudget::new(&support::budget_config()),
    )
    .expect("starts");
    Rig {
        server,
        descriptors: names().expect("names"),
        store,
        fake,
    }
}

pub fn call(r: &Rig, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(
        r.server.local_addr(),
        method,
        target,
        body.map(str::as_bytes),
    )
}

pub fn get(r: &Rig, target: &str) -> support::Reply {
    call(r, "GET", target, None)
}

pub fn index(r: &Rig, name: &str, shards: u32) {
    r.descriptors
        .create(
            &IndexRecord::new(name, &format!("{name}-uuid"), shards),
            1,
            &mut vec![0u8; BUF],
        )
        .expect("created");
}

pub fn health_of(r: &Rig, index: &str, shards: &[(u32, HeadRead)]) {
    r.fake
        .indices
        .lock()
        .expect("lock")
        .insert(index.to_owned(), IndexInput::Shards(shards.to_vec()));
}

/// The requests `work` sends to the store, per kind.
pub fn sent<T>(r: &Rig, work: impl FnOnce() -> T) -> (T, Vec<(S3Op, u64)>) {
    let meter = r.store.meter();
    let before = S3Op::ALL.map(|op| meter.count(op));
    let out = work();
    let added = S3Op::ALL
        .iter()
        .zip(before)
        .map(|(op, b)| (*op, meter.count(*op).saturating_sub(b)))
        .filter(|(_, n)| *n > 0)
        .collect();
    (out, added)
}

/// The status of `method target` whose body goes as `chunks` with no
/// declared length.
pub fn chunked_status(r: &Rig, method: &str, target: &str, chunks: &[&[u8]]) -> u16 {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(r.server.local_addr()).expect("connects");
    s.set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .expect("timeout");
    let head = format!(
        "{method} {target} HTTP/1.1\r\nhost: test\r\nconnection: close\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n"
    );
    s.write_all(head.as_bytes()).expect("sends head");
    for chunk in chunks {
        let _ = s.write_all(format!("{:x}\r\n", chunk.len()).as_bytes());
        let _ = s.write_all(chunk);
        let _ = s.write_all(b"\r\n");
    }
    let _ = s.write_all(b"0\r\n\r\n");
    let mut raw = Vec::new();
    let mut buf = [0u8; 4 << 10];
    while let Ok(n) = s.read(&mut buf) {
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    String::from_utf8_lossy(&raw)
        .split(' ')
        .nth(1)
        .and_then(|v| v.parse().ok())
        .expect("a status")
}
