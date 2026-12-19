//! A fleet of nodes in three zones holding `ebs` indices over one file
//! store, shared by the zone-loss and plugin-state boot tests: the switch
//! on, holders confirming copies, the quorum log on, every node's local
//! copies in a directory of its own so a node can be killed and started
//! again over the same disk.

// ARITH: test offsets, counts and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
#![allow(dead_code)]

#[path = "../support/seed.rs"]
pub mod seed;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oss_blob::state::BlobState;
use oss_blob::{BlobStore, FsStore};
use oss_cluster::holdings::Holdings;
use oss_cluster::holdings::pending::PendingRepairs;
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

use crate::support;

/// Settings of an `ebs` index in the object store's bucket of its own.
pub const EBS: &str =
    r#"{"settings":{"index.serverless.storage.mode":"ebs","index.serverless.bucket":"off"}}"#;

/// How many zones the fleet's nodes are spread over (3 unless a test sets it,
/// while it alone starts a fleet).
pub static ZONES: AtomicUsize = AtomicUsize::new(3);

/// The lease time, in milliseconds, nodes start with (3 s unless a test
/// sets it, while it alone starts a fleet).
pub static LEASE_TTL_MILLIS: AtomicU64 = AtomicU64::new(3_000);

/// The transport ports of the three state voters (`n1`, `n2`, `n3`, one a
/// zone) when the fleet keeps its catalog, leases and shards' registers on
/// the state group; empty for the object store (set by a test while it
/// alone starts a fleet).
pub static GROUP: Mutex<Vec<u16>> = Mutex::new(Vec::new());

/// Cluster settings a test adds to the fleet's, written before each node
/// starts.
pub static EXTRA: Mutex<Vec<(&'static str, &'static str)>> = Mutex::new(Vec::new());

/// Node `id` in `zone` of a fleet whose holders confirm copies; started
/// again over the same `root` it takes its local copies back.
pub fn zoned(store: &Arc<dyn BlobStore>, root: &Path, id: &str, zone: &str) -> Node {
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    let ttl = LEASE_TTL_MILLIS.load(Ordering::Relaxed).to_string();
    let extra = EXTRA
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let mut set: Vec<(&str, Option<&str>)> = extra.iter().map(|(k, v)| (*k, Some(*v))).collect();
    set.push(("serverless.lease.ttl_millis", Some(ttl.as_str())));
    oss_meta::ClusterConfig::new(Arc::clone(store), "")
        .unwrap()
        .update(&set, &mut buf)
        .unwrap();
    oss_meta::ClusterConfig::new(Arc::clone(store), "")
        .unwrap()
        .update(
            &[
                (
                    "cluster.routing.allocation.disk.threshold_enabled",
                    Some("false"),
                ),
                (
                    "cluster.routing.allocation.awareness.attributes",
                    Some("zone"),
                ),
                (
                    "cluster.routing.allocation.unassigned.node_left.delayed_timeout",
                    Some("1s"),
                ),
                ("serverless.copies.holder.enabled", Some("true")),
                ("serverless.copies.confirm_timeout_millis", Some("2000")),
                ("serverless.wal.node_log.quorum.replica.workers", Some("2")),
                (
                    "serverless.wal.node_log.quorum.ack_timeout_millis",
                    Some("1000"),
                ),
                ("serverless.wal.node_log.quorum.enabled", Some("true")),
                (
                    "serverless.wal.node_log.quorum.replica.enabled",
                    Some("true"),
                ),
            ],
            &mut buf,
        )
        .unwrap();
    let copies = root.join(format!("copies-{id}")).display().to_string();
    let root = root.join("store").display().to_string();
    let lookup = |key: &str| match key {
        "OSS_LOCAL_COPY_DIR" => Some(copies.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("16777216".to_owned()),
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("1000".to_owned()),
        "OSS_NODE_ID" => Some(id.to_owned()),
        "OSS_NODE_ATTR_ZONE" => Some(zone.to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_CLUSTER_SETTINGS_POLL_MS" => Some("100".to_owned()),
        "OSS_JANITOR_EVERY_MS" => Some("200".to_owned()),
        "OSS_DRAIN_SETTLE_MS" => Some("500".to_owned()),
        _ => None,
    };
    let voters = GROUP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let state = root_dir_of(&copies).join(format!("state-{id}"));
    let group = group_lookup(id, &voters, &state);
    let config = seed::node_config(|key: &str| group(key).or_else(|| lookup(key)));
    start(&config).expect("starts")
}

/// The directory a node's own directories sit in.
fn root_dir_of(copies: &str) -> PathBuf {
    Path::new(copies)
        .parent()
        .map_or_else(PathBuf::new, Path::to_path_buf)
}

/// The keys a node of a fleet on the state group takes besides the rest:
/// a voter (`n1` to `n3`, at `ports`) runs a replica at its fixed port.
fn group_lookup(id: &str, ports: &[u16], state: &Path) -> impl Fn(&str) -> Option<String> + use<> {
    let on = !ports.is_empty();
    let voter = id
        .strip_prefix('n')
        .and_then(|n| n.parse::<usize>().ok())
        .and_then(|n| ports.get(n.wrapping_sub(1)).copied());
    let voters: Vec<String> = ports
        .iter()
        .enumerate()
        .map(|(i, p)| format!("{}=n{}@127.0.0.1:{p}", i + 1, i + 1))
        .collect();
    let (voters, state) = (voters.join(","), state.display().to_string());
    move |key: &str| match key {
        _ if !on => None,
        "OSS_TRANSPORT_ADDR" => voter.map(|p| format!("127.0.0.1:{p}")),
        "serverless.state.dir" if voter.is_some() => Some(state.clone()),
        "serverless.state.enabled" if voter.is_some() => Some("true".to_owned()),
        "serverless.state.voters" => Some(voters.clone()),
        "serverless.state.backend"
        | "serverless.state.metadata.backend"
        | "serverless.state.membership.backend"
        | "serverless.state.shards.backend" => Some("group".to_owned()),
        _ => None,
    }
}

/// A free local port.
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("a port")
}

/// Whether `check` holds within `secs` seconds, asked every 200 ms.
pub fn until(secs: u64, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if check() {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The `serverless_copies` stats of `node`.
pub fn stats(node: &Node) -> String {
    support::request(
        node.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_copies",
        None,
    )
    .text()
}

/// The number after the first `"key":` in `text`.
pub fn count(text: &str, key: &str) -> Option<u64> {
    let at = text.find(&format!("\"{key}\":"))? + key.len() + 3;
    text[at..]
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

fn state(root: &Path) -> BlobState {
    BlobState::new(Arc::new(FsStore::new(root).unwrap()))
}

/// The shards node `node`'s holdings record names.
pub fn recorded(root: &Path, node: &str) -> Vec<String> {
    let mut found = Vec::new();
    Holdings::read(&state(root), "", node, &mut |s| found.push(s.to_owned())).unwrap();
    found
}

/// The nodes the pending repairs register names.
pub fn pending(root: &Path) -> Vec<String> {
    let (_, entries) = PendingRepairs::new(&state(root), "")
        .unwrap()
        .read()
        .unwrap();
    entries.into_iter().map(|e| e.node_id).collect()
}

/// A fleet holding the `ebs` index `kept` that holds no segment object
/// in the object store.
pub struct Fleet {
    pub dir: TempDir,
    pub root: PathBuf,
    pub store: Arc<dyn BlobStore>,
    pub nodes: Vec<Option<Node>>,
    pub uuid: String,
    /// The shard's writer and a node holding it besides.
    pub writer: usize,
    pub holder: usize,
}

impl Fleet {
    /// The node's id and zone: `n1` in `az1`, `n2` in `az2`, `n3` in `az3`,
    /// `n4` in `az1` again.
    pub fn name(i: usize) -> (String, String) {
        (
            format!("n{}", i + 1),
            format!("az{}", i % ZONES.load(Ordering::Relaxed) + 1),
        )
    }

    /// The zone of node `i`.
    pub fn zone(i: usize) -> usize {
        i % ZONES.load(Ordering::Relaxed)
    }

    /// Starts node `i` again over its own disk.
    pub fn restart(&mut self, i: usize) {
        let (id, zone) = Self::name(i);
        self.nodes[i] = Some(zoned(&self.store, self.dir.path(), &id, &zone));
    }

    /// The running nodes.
    pub fn live(&self) -> Vec<&Node> {
        self.nodes.iter().flatten().collect()
    }

    /// Every running node's copies stats, one a line.
    pub fn all_stats(&self) -> String {
        self.live()
            .iter()
            .map(|n| stats(n))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// `fleet` nodes over three zones, the switch on, one document written to
/// a one-shard `ebs` index and published to a holder besides its writer,
/// its published commit holding no segment object in the object store.
pub fn ebs_fleet(fleet: usize) -> Fleet {
    let dir = TempDir::new("ebs-zone");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&root).unwrap());
    // Voters on the state group start together: each waits for a quorum.
    let voters = GROUP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    let together: Vec<_> = (0..voters.min(fleet))
        .map(|i| {
            let (store, base) = (Arc::clone(&store), dir.path().to_owned());
            std::thread::spawn(move || {
                let (id, zone) = Fleet::name(i);
                zoned(&store, &base, &id, &zone)
            })
        })
        .collect();
    let mut nodes: Vec<Option<Node>> = together
        .into_iter()
        .map(|t| Some(t.join().expect("a voter starts")))
        .collect();
    for i in nodes.len()..fleet {
        let (id, zone) = Fleet::name(i);
        nodes.push(Some(zoned(&store, dir.path(), &id, &zone)));
    }
    let first = nodes[0].as_ref().expect("running");
    let on = r#"{"persistent":{"serverless.storage.ebs.enabled":true}}"#;
    let set = support::request(
        first.addr(),
        "PUT",
        "/_cluster/settings",
        Some(on.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    assert!(
        until(30, || support::request(
            first.addr(),
            "PUT",
            "/kept",
            Some(EBS.as_bytes())
        )
        .status
            == 200),
        "created"
    );
    let doc = br#"{"n":1}"#;
    assert!(
        until(60, || {
            let put = support::request(first.addr(), "PUT", "/kept/_doc/1", Some(doc));
            (200..300).contains(&put.status)
        }),
        "never written"
    );
    let got = support::request(first.addr(), "GET", "/kept/_settings", None).text();
    let at = got.find(r#""uuid":""#).expect("uuid") + 8;
    let uuid = got[at..].split('"').next().expect("closed").to_owned();
    // The writer kept its own copy and another node holds the commit.
    let (mut writer, mut holder) = (None, None);
    assert!(
        until(60, || {
            let _ = support::request(first.addr(), "POST", "/kept/_refresh", None);
            let all: Vec<String> = nodes.iter().flatten().map(stats).collect();
            writer = all
                .iter()
                .position(|s| count(s, "own_kept").is_some_and(|n| n > 0));
            holder = (0..fleet).find(|&i| {
                Some(i) != writer
                    && recorded(&root, &format!("n{}", i + 1))
                        .iter()
                        .any(|l| l.starts_with(&uuid))
            });
            writer.is_some() && holder.is_some()
        }),
        "no writer kept and no other node holds: {:?}",
        nodes.iter().flatten().map(stats).collect::<Vec<_>>()
    );
    let (writer, holder) = (writer.expect("a writer"), holder.expect("a holder"));
    let mut uploaded = support::segment_objects(&root, "kept");
    uploaded.extend(pack_objects(&root));
    assert_eq!(
        uploaded,
        Vec::<String>::new(),
        "an ebs publish uploads no segment object and no node pack"
    );
    Fleet {
        dir,
        root,
        store,
        nodes,
        uuid,
        writer,
        holder,
    }
}

/// Every node pack blob in the store at `root` (`packs/<node>/e=<epoch>/`):
/// segment bytes of small shards of any index, which an `ebs` shard never
/// writes.
pub fn pack_objects(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(nodes) = std::fs::read_dir(root.join("packs")) else {
        return found;
    };
    for node in nodes.flatten() {
        let Ok(epochs) = std::fs::read_dir(node.path()) else {
            continue;
        };
        for epoch in epochs.flatten() {
            if epoch.file_type().is_ok_and(|t| t.is_dir())
                && epoch.file_name().to_string_lossy().starts_with("e=")
            {
                for blob in std::fs::read_dir(epoch.path())
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    found.push(blob.path().display().to_string());
                }
            }
        }
    }
    found
}

/// Whether a lease under the store's `cluster/members/` says its writer's
/// open quorum epoch is degraded (docs/specs/ebs-health D5).
// A lease is a few hundred bytes.
#[allow(clippy::disallowed_methods)]
pub fn a_lease_says_degraded(root: &std::path::Path) -> bool {
    const DEGRADED: &[u8] = b"\"degraded\":true";
    fn walk(dir: &std::path::Path, members: bool) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        entries.flatten().any(|e| {
            let path = e.path();
            let members = members || path.to_string_lossy().contains("members");
            if path.is_dir() {
                walk(&path, members)
            } else {
                members
                    && std::fs::read(&path)
                        .is_ok_and(|b| b.windows(DEGRADED.len()).any(|w| w == DEGRADED))
            }
        })
    }
    walk(&root.join("cluster"), false)
}
