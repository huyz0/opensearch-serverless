//! A rig for the multi-node suite: three real nodes on one object store
//! behind an S3 HTTP front end with the request latency the Java shell's
//! test kit injects, or on a RustFS process when `RUSTFS_BIN` names one.

// Each test file uses part of the rig.
#![allow(dead_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "freeze.rs"]
mod freeze;

pub use freeze::Freezer;

use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use oss_blob::emulator::faults::Latency;
use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::{self, Credentials, Scope, UNSIGNED_PAYLOAD};
use oss_blob::{Emulator, S3Op};
use oss_node::boot::{Node, NodeConfig, start};

#[allow(unused_imports)]
pub use support::{Reply, request, request_with};

const ACCESS: &str = "suiteaccess";
const SECRET: &str = "suitesecret";
const BUCKET: &str = "suite";
const REGION: &str = "us-east-1";

/// The store the nodes share.
enum Backing {
    /// The in-process emulator behind its S3 front end, with latency.
    Emulated(S3Server),
    /// A RustFS process; killed when the cluster is dropped.
    RustFs(Child, std::path::PathBuf),
}

impl Drop for Backing {
    fn drop(&mut self) {
        if let Self::RustFs(child, dir) = self {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Nodes sharing one store; a slot is empty once its node is stopped.
pub struct Cluster {
    endpoint: String,
    ttl: u64,
    nodes: Vec<Option<Node>>,
    ids: Vec<String>,
    settings: Vec<(String, String)>,
    /// The freezer a node's store traffic goes through, by slot.
    freezers: Vec<Option<Freezer>>,
    _backing: Backing,
}

/// The latency profile of the Java shell's test kit: GET 20-30 ms, PUT
/// 40-60 ms, LIST 40-70 ms, scaled down by `divisor` to keep a run short.
fn profile(emulator: &Emulator, divisor: u32) {
    let ms = |base: u64, jitter: u64| Latency {
        base: Duration::from_millis(base)
            .checked_div(divisor)
            .unwrap_or_default(),
        jitter: Duration::from_millis(jitter)
            .checked_div(divisor)
            .unwrap_or_default(),
    };
    emulator.set_latency(S3Op::Get, ms(20, 10));
    emulator.set_latency(S3Op::GetRange, ms(20, 10));
    emulator.set_latency(S3Op::Head, ms(20, 10));
    emulator.set_latency(S3Op::Put, ms(40, 20));
    emulator.set_latency(S3Op::List, ms(40, 30));
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("a port")
        .local_addr()
        .expect("an address")
        .port()
}

/// Creates the bucket, retrying while the store answers 503: RustFS accepts
/// connections before it can serve requests.
fn create_bucket(endpoint: &str, host: &str) {
    let started = Instant::now();
    loop {
        let status = put_bucket(endpoint, host);
        if status != 503 || started.elapsed() > Duration::from_secs(30) {
            assert_eq!(status, 200, "create bucket");
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn put_bucket(endpoint: &str, host: &str) -> u16 {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs();
    let date = sigv4::amz_date(now);
    let headers = [
        ("host", host),
        ("x-amz-content-sha256", UNSIGNED_PAYLOAD),
        ("x-amz-date", date.as_str()),
    ];
    let path = format!("/{BUCKET}");
    let canonical = sigv4::canonical_request("PUT", &path, "", &headers, UNSIGNED_PAYLOAD);
    let scope = Scope {
        date: &date[..8],
        region: REGION,
        service: "s3",
    };
    let auth = sigv4::authorization(&Credentials::new(ACCESS, SECRET), &scope, &date, &canonical);
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .proxy(None)
            .build(),
    );
    let response = agent
        .put(&format!("{endpoint}{path}"))
        .header("x-amz-content-sha256", UNSIGNED_PAYLOAD)
        .header("x-amz-date", &date)
        .header("authorization", &auth)
        .send_empty()
        .expect("the bucket request");
    response.status().as_u16()
}

impl Cluster {
    /// An empty cluster over the emulator with latency (`divisor` 1 is
    /// the Java profile), or over RustFS when `RUSTFS_BIN` is set and
    /// `rustfs` asks for it. Leases last `ttl_ms`.
    pub fn new(ttl_ms: u64, divisor: u32, rustfs: bool) -> Option<Self> {
        if rustfs {
            let bin = std::env::var_os("RUSTFS_BIN")?;
            let dir = std::env::temp_dir().join(format!("oss-suite-rustfs-{}", free_port()));
            std::fs::create_dir_all(&dir).expect("a directory");
            let host = format!("127.0.0.1:{}", free_port());
            let child = Command::new(bin)
                .arg(&dir)
                .env("RUSTFS_ADDRESS", &host)
                .env("RUSTFS_VOLUMES", &dir)
                .env("RUSTFS_ACCESS_KEY", ACCESS)
                .env("RUSTFS_SECRET_KEY", SECRET)
                .env("RUSTFS_CONSOLE_ENABLE", "false")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("RUSTFS_BIN starts");
            let backing = Backing::RustFs(child, dir);
            let started = Instant::now();
            while TcpStream::connect(&host).is_err() {
                assert!(
                    started.elapsed() < Duration::from_secs(30),
                    "RustFS did not listen"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
            let endpoint = format!("http://{host}");
            create_bucket(&endpoint, &host);
            return Some(Self {
                endpoint,
                ttl: ttl_ms,
                nodes: Vec::new(),
                ids: Vec::new(),
                settings: Vec::new(),
                freezers: Vec::new(),
                _backing: backing,
            });
        }
        let emulator = Arc::new(Emulator::new(1 << 30, 7));
        profile(&emulator, divisor);
        let server = S3Server::start(emulator, BUCKET, REGION, Credentials::new(ACCESS, SECRET))
            .expect("the S3 front end");
        Some(Self {
            endpoint: server.endpoint(),
            ttl: ttl_ms,
            nodes: Vec::new(),
            ids: Vec::new(),
            settings: Vec::new(),
            freezers: Vec::new(),
            _backing: Backing::Emulated(server),
        })
    }

    /// The configuration of the node `id`: a knob that moved to the cluster
    /// register is read from it, as a node's start reads it, and otherwise
    /// takes what this rig sets for the variable it used to be.
    ///
    /// This differs from a node's start (`persisted::over`) on purpose where
    /// the register does not set a knob, or sets a value it refuses: a node
    /// takes the default there, and the rig takes its own variable, so the
    /// suites that set a moved knob through the rig (its lease lifetime among
    /// them) keep running as they did.
    fn config(&self, id: &str) -> NodeConfig {
        use oss_types::settings::Source;
        let register = oss_node::boot::persisted::register(|k| self.lookup("rig", k))
            .expect("the register opens");
        let mut buf = vec![0u8; 6 * oss_format::MAX_CLUSTER_SETTINGS_BYTES];
        let held = register
            .read(&mut buf)
            .expect("the register reads")
            .settings;
        let moved = oss_node::boot::persisted::moved();
        NodeConfig::from_lookup(|key: &str| {
            moved
                .iter()
                .find(|(var, _)| *var == key)
                .and_then(|(_, setting)| {
                    held.value(setting.key)
                        .filter(|v| setting.check(v).is_ok())
                        .map(str::to_owned)
                })
                .or_else(|| self.lookup(id, key))
        })
        .expect("a valid configuration")
    }

    /// The variable `key` of the node `id`.
    fn lookup(&self, id: &str, key: &str) -> Option<String> {
        let ttl = self.ttl.to_string();
        if let Some((_, value)) = self.settings.iter().find(|(k, _)| k == key) {
            return Some(value.clone());
        }
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "s3",
                "OSS_S3_ENDPOINT" => self.endpoint.as_str(),
                "OSS_S3_BUCKET" => BUCKET,
                "OSS_S3_REGION" => REGION,
                "OSS_S3_ACCESS_KEY" => ACCESS,
                "OSS_S3_SECRET_KEY" => SECRET,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_LEASE_TTL_MS" => ttl.as_str(),
                "OSS_MEMORY_BYTES" => "8589934592",
                // The soak turns merging on for its Rust nodes from the environment.
                "OSS_WRITER_MERGE" => return std::env::var(key).ok(),
                _ => return None,
            }
            .to_owned(),
        )
    }

    /// Sets `key` (an `OSS_*` variable) for the nodes started after this.
    pub fn set(&mut self, key: &str, value: &str) {
        self.settings.retain(|(k, _)| k != key);
        self.settings.push((key.to_owned(), value.to_owned()));
    }

    /// Starts the node `id` and returns its slot.
    pub fn add(&mut self, id: &str) -> usize {
        let node = start(&self.config(id)).expect("the node starts");
        self.nodes.push(Some(node));
        self.ids.push(id.to_owned());
        self.freezers.push(None);
        self.nodes.len().saturating_sub(1)
    }

    /// Starts the node `id` with its object-store traffic going through a
    /// [`Freezer`], and returns its slot.
    pub fn add_behind(&mut self, id: &str) -> usize {
        let upstream = self
            .endpoint
            .strip_prefix("http://")
            .expect("a plain HTTP endpoint")
            .to_owned();
        let freezer = Freezer::start(&upstream);
        self.settings.retain(|(k, _)| k != "OSS_S3_ENDPOINT");
        self.settings
            .push(("OSS_S3_ENDPOINT".to_owned(), freezer.endpoint()));
        let slot = self.add(id);
        self.settings.retain(|(k, _)| k != "OSS_S3_ENDPOINT");
        self.freezers[slot] = Some(freezer);
        slot
    }

    /// Freezes the store traffic of the node in `slot` (see [`Freezer`]).
    pub fn freeze(&self, slot: usize) {
        self.freezers[slot]
            .as_ref()
            .expect("the node was started behind a freezer")
            .freeze();
    }

    /// Releases what the freezer of `slot` holds.
    pub fn thaw(&self, slot: usize) {
        self.freezers[slot]
            .as_ref()
            .expect("the node was started behind a freezer")
            .thaw();
    }

    /// The node in `slot`.
    pub fn node(&self, slot: usize) -> &Node {
        self.nodes[slot].as_ref().expect("the node is running")
    }

    /// How many `op` requests the emulator has counted.
    pub fn sent(&self, op: S3Op) -> u64 {
        use oss_blob::BlobStore;
        match &self._backing {
            Backing::Emulated(server) => server.store().meter().count(op),
            Backing::RustFs(..) => panic!("RustFS has no meter"),
        }
    }

    /// How many `op` requests the emulator has counted for keys starting
    /// with `prefix`.
    pub fn sent_under(&self, op: S3Op, prefix: &str) -> u64 {
        match &self._backing {
            Backing::Emulated(server) => server.store().requests_under(op, prefix),
            Backing::RustFs(..) => panic!("RustFS has no per-key count"),
        }
    }

    /// Every request the emulator has counted, and the bytes it has served.
    pub fn sent_total(&self) -> (u64, u64) {
        use oss_blob::BlobStore;
        match &self._backing {
            Backing::Emulated(server) => {
                let meter = server.store().meter();
                (meter.total(), meter.bytes_read())
            }
            Backing::RustFs(..) => panic!("RustFS has no meter"),
        }
    }

    /// The slot of the node the head of `index` shard `shard` names as its
    /// owner, read from the emulated store; `None` before any take, or when
    /// the owner is not one of this cluster's nodes.
    pub fn owner_slot(&self, index: &str, shard: u32) -> Option<usize> {
        use oss_blob::BlobStore;
        let Backing::Emulated(server) = &self._backing else {
            panic!("the owner is read from the emulator");
        };
        let key = oss_cluster::heads::shard_head_key("", index, shard);
        let mut buf = vec![0u8; 1 << 16];
        let read = server.store().read_register(&key, &mut buf).ok()??;
        let head = oss_format::ShardHead::parse(buf.get(..read.len)?).ok()?;
        let owner = head.owner_node_id?;
        self.ids.iter().position(|id| *id == owner)
    }

    /// The node id the head of `index` shard `shard` names as its owner,
    /// whether or not that node is one of this cluster's slots.
    pub fn owner_id(&self, index: &str, shard: u32) -> Option<String> {
        use oss_blob::BlobStore;
        let Backing::Emulated(server) = &self._backing else {
            panic!("the owner is read from the emulator");
        };
        let key = oss_cluster::heads::shard_head_key("", index, shard);
        let mut buf = vec![0u8; 1 << 16];
        let read = server.store().read_register(&key, &mut buf).ok()??;
        let head = oss_format::ShardHead::parse(buf.get(..read.len)?).ok()?;
        head.owner_node_id.map(|id| id.to_string())
    }

    /// Whether the lease of `node_id` is marked revoked, read from the
    /// emulated store; `None` when it is absent.
    #[allow(dead_code)]
    pub fn lease_revoked(&self, node_id: &str) -> Option<bool> {
        use oss_blob::BlobStore;
        let Backing::Emulated(server) = &self._backing else {
            panic!("the lease is read from the emulator");
        };
        let key = format!("cluster/members/lease-{node_id}");
        let mut buf = vec![0u8; 1 << 16];
        let read = server.store().read_register(&key, &mut buf).ok()??;
        let lease = oss_format::NodeLease::parse(buf.get(..read.len)?).ok()?;
        Some(lease.revoked)
    }

    /// The slot of the live node that owns `index`'s managed-index runs: the
    /// rendezvous winner on its name among the nodes that run.
    #[allow(dead_code)]
    pub fn ism_owner_slot(&self, index: &str) -> Option<usize> {
        let live = self.live();
        let ids: Vec<&str> = live.iter().map(|s| self.ids[*s].as_str()).collect();
        let key = oss_cluster::placement::ShardKey::new(index, 0);
        let winner = oss_cluster::placement::owner(key, ids.iter().copied())?;
        self.ids.iter().position(|id| id == winner)
    }

    /// The `held` shards a node's lease reports, from the emulated store;
    /// -1 when it says none or has no lease.
    pub fn held_of(&self, slot: usize) -> i32 {
        use oss_blob::BlobStore;
        let Backing::Emulated(server) = &self._backing else {
            panic!("the lease is read from the emulator");
        };
        let key = oss_format::lease_key("", &self.ids[slot]).expect("a key");
        let mut buf = vec![0u8; 1 << 16];
        let Ok(Some(read)) = server.store().read_register(&key, &mut buf) else {
            return -1;
        };
        oss_format::NodeLease::parse(&buf[..read.len]).map_or(-1, |lease| lease.held)
    }

    /// The slots whose node runs.
    pub fn live(&self) -> Vec<usize> {
        (0..self.nodes.len())
            .filter(|i| self.nodes[*i].is_some())
            .collect()
    }

    /// Stops the node in `slot` as a killed process stops.
    pub fn kill(&mut self, slot: usize) {
        self.nodes[slot]
            .take()
            .expect("the node is running")
            .crash();
    }

    /// Retires the node in `slot`, publishing what it holds so a node
    /// started after reads it.
    pub fn retire(&mut self, slot: usize) {
        let node = self.nodes[slot].take().expect("the node is running");
        let kept = node.kept_cache();
        let _ = node.retire(60_000);
        // As the process does: a kept page cache is saved once retired.
        if let Some(cache) = kept {
            cache.save();
        }
    }

    /// One REST call to the node in `slot`.
    pub fn call(&self, slot: usize, method: &str, target: &str, body: Option<&str>) -> Reply {
        support::request(
            self.node(slot).addr(),
            method,
            target,
            body.map(str::as_bytes),
        )
    }

    /// Writes the cluster setting `key` into the register, as a
    /// `PUT /_cluster/settings` does, for a process started after this: a
    /// process reads its lease lifetime there, not from the environment.
    pub fn put_setting(&self, key: &str, value: &str) {
        let register = oss_node::boot::persisted::register(|k| self.lookup("rig", k))
            .expect("the register opens");
        let mut buf = vec![0u8; 6 * oss_format::MAX_CLUSTER_SETTINGS_BYTES];
        register
            .update(&[(key, Some(value))], &mut buf)
            .expect("the register takes the setting");
    }

    /// The S3 endpoint, bucket, region and credentials the nodes share, for
    /// a process that is not one of this cluster's nodes.
    pub fn store(
        &self,
    ) -> (
        String,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    ) {
        (self.endpoint.clone(), BUCKET, REGION, ACCESS, SECRET)
    }

    /// The nodes the node in `slot` counts in its cluster health.
    pub fn nodes_seen(&self, slot: usize) -> u64 {
        let health = self.call(slot, "GET", "/_cluster/health", None);
        assert_eq!(health.status, 200, "{}", health.text());
        let text = health.text();
        let (_, rest) = text
            .split_once("\"number_of_nodes\":")
            .expect("health reports nodes");
        rest.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .expect("a number")
    }
}

/// Waits until `done`, failing with `what` after `secs`.
pub fn wait_for(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(secs), "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}
