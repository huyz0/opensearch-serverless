//! A node serving the compat indexes the Java shell wrote
//! (fixtures/compat-blobs) from the in-process emulator, and a minimal
//! HTTP client.

// ARITH: reply offsets and sizes are small; an overflow panics the test,
// which fails it as it should.
#![allow(dead_code, clippy::arithmetic_side_effects, clippy::disallowed_methods)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{BlobStore, Emulator, PooledStore, S3Op, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_node::search::{SearchService, routes, start_reader};
use oss_rest::{Router, Server, ServerConfig};

/// The node id shard failures name.
pub const NODE: &str = "node-1";

fn blobs_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/compat-blobs")
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    for entry in std::fs::read_dir(dir).expect("fixture dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            walk(root, &path, out);
        } else if path.file_name().is_some_and(|n| n != "README.md") {
            let key = path
                .strip_prefix(root)
                .expect("under root")
                .to_string_lossy()
                .replace('\\', "/");
            out.push((key, std::fs::read(&path).expect("read fixture")));
        }
    }
}

/// An emulator holding every compat blob at its key.
pub fn store() -> Arc<PooledStore<Emulator>> {
    loaded(Emulator::new(64 << 20, 1))
}

pub mod ports;
#[cfg(feature = "writer")]
pub mod wildcard;

/// `inner` holding every compat blob at its key, behind a buffer pool.
pub fn loaded<S: BlobStore>(inner: S) -> Arc<PooledStore<S>> {
    loaded_sized(inner, 16, std::time::Duration::ZERO)
}

/// `loaded` with `count` buffers and a wait of `wait` for a free one.
pub fn loaded_sized<S: BlobStore>(
    inner: S,
    count: usize,
    wait: std::time::Duration,
) -> Arc<PooledStore<S>> {
    let total = (8usize << 20).max(count * SMALL_BUFFER * 2);
    let config = BudgetConfig::new(total)
        .with_pool(Pool::Transport, total)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, count).expect("fits");
    let store = PooledStore::new(inner, buffers).with_wait(wait);
    let mut blobs = Vec::new();
    let root = blobs_root();
    walk(&root, &root, &mut blobs);
    assert!(blobs.len() >= 14, "compat blobs missing: {}", blobs.len());
    for (key, bytes) in &blobs {
        store
            .put(key, &mut SliceSource::new(bytes))
            .expect("load blob");
    }
    Arc::new(store)
}

/// Puts the blobs of the index `spec` describes, built by the engine.
pub fn put_built(store: &PooledStore<Emulator>, spec: &oss_testkit::index::Spec) {
    for (key, bytes) in oss_testkit::index::blobs("", spec) {
        store
            .put(&key, &mut SliceSource::new(&bytes))
            .expect("put built blob");
    }
}

/// Every request kind's count so far.
pub fn counts(store: &PooledStore<Emulator>) -> [u64; 7] {
    S3Op::ALL.map(|op| store.store().meter().count(op))
}

/// A running node.
pub struct Node {
    pub server: Server,
    pub store: Arc<PooledStore<Emulator>>,
    pub service: Arc<SearchService<Emulator>>,
}

impl Node {
    pub fn addr(&self) -> SocketAddr {
        self.server.local_addr()
    }
}

/// The server's sizing for tests: a few workers.
pub fn server_config() -> ServerConfig {
    ServerConfig {
        workers: 4,
        max_connections: 16,
        body_buffers: 4,
        ..ServerConfig::default()
    }
}

/// Held by a test that sets the process-wide Painless switch or whose answer
/// depends on it, for its whole run, so tests of one binary running in
/// parallel do not flip it under each other.
#[allow(dead_code)]
pub static PAINLESS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Starts a reader node over the compat blobs.
pub fn start() -> Node {
    start_with(store(), &MemoryBudget::new(&budget_config()))
}

pub fn budget_config() -> BudgetConfig {
    budget_config_with_bodies(16 << 20)
}

/// As [`budget_config`], with a request-body pool of `bytes`.
pub fn budget_config_with_bodies(bytes: usize) -> BudgetConfig {
    BudgetConfig::new(64 << 20)
        .with_pool(Pool::RequestBodies, bytes)
        .and_then(|c| c.with_pool(Pool::OpenIndexes, 16 << 20))
        .expect("fits")
}

pub fn start_with(store: Arc<PooledStore<Emulator>>, budget: &MemoryBudget) -> Node {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let (server, service) = start_reader(
        listener,
        server_config(),
        Arc::clone(&store),
        "",
        NODE,
        budget,
    )
    .expect("starts");
    Node {
        server,
        store,
        service,
    }
}

/// Starts a node whose `open_indexes` pool holds `open_pool` bytes.
pub fn start_service(store: Arc<PooledStore<Emulator>>, open_pool: usize) -> Node {
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    let open = MemoryBudget::new(
        &BudgetConfig::new(open_pool)
            .with_pool(Pool::OpenIndexes, open_pool)
            .expect("fits"),
    );
    let service = Arc::new(SearchService::new(
        Arc::clone(&store),
        cache,
        "",
        NODE,
        &open,
    ));
    let router = routes(Router::new(), Arc::clone(&service)).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&budget_config());
    let server = Server::start(listener, server_config(), router, &budget).expect("starts");
    Node {
        server,
        store,
        service,
    }
}

/// Puts the descriptor of `from` at `name`, with `edit` applied to its
/// JSON: the commit it names stays `from`'s.
pub fn put_variant<S: BlobStore>(
    store: &PooledStore<S>,
    from: &str,
    name: &str,
    edit: impl Fn(&str) -> String,
) {
    let path = blobs_root().join("indices").join(from);
    let bytes = std::fs::read(path).expect("descriptor");
    let (generation, json) = bytes.split_at(8);
    let mut out = generation.to_vec();
    out.extend_from_slice(edit(std::str::from_utf8(json).expect("utf-8")).as_bytes());
    store
        .put(&format!("indices/{name}"), &mut SliceSource::new(&out))
        .expect("put variant");
}

/// Puts every blob of shard 0 of `index` (whose uuid is `uuid`) again as
/// shard `shard`, so a variant descriptor of more shards finds them.
pub fn put_shard_copy<S: BlobStore>(store: &PooledStore<S>, index: &str, uuid: &str, shard: u32) {
    let from = format!("{index}#{uuid}#0");
    let root = blobs_root().join("segments").join(&from);
    let mut blobs = Vec::new();
    walk(&root, &root, &mut blobs);
    assert!(!blobs.is_empty(), "no blobs under {from}");
    for (key, bytes) in blobs {
        store
            .put(
                &format!("segments/{index}#{uuid}#{shard}/{key}"),
                &mut SliceSource::new(&bytes),
            )
            .expect("put shard blob");
    }
}

/// Puts shard `shard` of `index`'s commit manifest again with `extra` (a JSON
/// member such as `"field_bounds":{...}`) added after its other members.
pub fn put_manifest_with<S: BlobStore>(
    store: &PooledStore<S>,
    index: &str,
    uuid: &str,
    shard: u32,
    extra: &str,
) {
    let path = blobs_root()
        .join("segments")
        .join(format!("{index}#{uuid}#0"))
        .join("manifest");
    let bytes = std::fs::read(path).expect("manifest");
    let (generation, json) = bytes.split_at(8);
    let json = std::str::from_utf8(json).expect("utf-8").trim_end();
    let body = json.strip_suffix('}').expect("an object");
    let mut out = generation.to_vec();
    out.extend_from_slice(format!("{body},{extra}}}").as_bytes());
    store
        .put(
            &format!("segments/{index}#{uuid}#{shard}/manifest"),
            &mut SliceSource::new(&out),
        )
        .expect("put manifest");
}

/// A reply.
#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Sends one request on its own connection and reads the reply to the end.
pub fn request(addr: SocketAddr, method: &str, target: &str, body: Option<&[u8]>) -> Reply {
    request_as(addr, method, target, body, None)
}

/// Standard base64 with padding.
pub fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, b| (n << 8) | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..=chunk.len() {
            out.push(char::from(A[((n >> (18 - 6 * i)) & 63) as usize]));
        }
        for _ in chunk.len()..3 {
            out.push('=');
        }
    }
    out
}

/// [`request`] with an `Authorization` header: `user:password` sent as basic
/// credentials, or the text as written when it starts with `raw:`.
pub fn request_as(
    addr: SocketAddr,
    method: &str,
    target: &str,
    body: Option<&[u8]>,
    auth: Option<&str>,
) -> Reply {
    request_with(addr, method, target, body, auth, &[])
}

/// [`request_as`] with more headers, each sent as written.
pub fn request_with(
    addr: SocketAddr,
    method: &str,
    target: &str,
    body: Option<&[u8]>,
    auth: Option<&str>,
    headers: &[(&str, &str)],
) -> Reply {
    let raw = exchange(addr, method, target, body, auth, headers).expect("send request");
    parse(&raw, method == "HEAD")
}

/// [`request`], or none when no reply head arrives before the connection
/// closes or the read times out: a node that may not answer at all.
pub fn try_request(
    addr: SocketAddr,
    method: &str,
    target: &str,
    body: Option<&[u8]>,
) -> Option<Reply> {
    let raw = exchange(addr, method, target, body, None, &[]).expect("send request");
    try_parse(&raw, method == "HEAD")
}

/// A starting node may refuse the connection or close it before replying.
pub fn health_ready(addr: SocketAddr) -> bool {
    exchange(addr, "GET", "/_cluster/health", None, None, &[])
        .ok()
        .and_then(|raw| try_parse(&raw, false))
        .is_some_and(|reply| reply.status == 200)
}

/// Sends one request and reads what comes back until the connection closes.
fn exchange(
    addr: SocketAddr,
    method: &str,
    target: &str,
    body: Option<&[u8]>,
    auth: Option<&str>,
    headers: &[(&str, &str)],
) -> std::io::Result<Vec<u8>> {
    let mut s = TcpStream::connect(addr)?;
    // A measurement over a large corpus can answer a refresh slowly.
    let wait = std::env::var("TEST_READ_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    s.set_read_timeout(Some(Duration::from_secs(wait)))
        .expect("timeout");
    let mut head = format!("{method} {target} HTTP/1.1\r\nhost: test\r\nconnection: close\r\n");
    if let Some(a) = auth {
        match a.strip_prefix("raw:") {
            Some(raw) => head.push_str(&format!("authorization: {raw}\r\n")),
            None => head.push_str(&format!(
                "authorization: Basic {}\r\n",
                base64(a.as_bytes())
            )),
        }
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(b) = body {
        head.push_str(&format!(
            "content-type: application/json\r\ncontent-length: {}\r\n",
            b.len()
        ));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes())?;
    if let Some(b) = body {
        // A server that answers before the body ends closes its side; the
        // reply is still there to read.
        let _ = s.write_all(b);
    }
    let mut raw = Vec::new();
    let mut buf = [0u8; 16 << 10];
    loop {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
    }
    Ok(raw)
}

fn parse(raw: &[u8], head_only: bool) -> Reply {
    try_parse(raw, head_only).expect("a head")
}

/// The reply in `raw`, or none when no head arrived (the connection closed
/// or the read timed out first).
fn try_parse(raw: &[u8], head_only: bool) -> Option<Reply> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..end]).expect("utf-8 head");
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse().ok())
        .expect("a status");
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let rest = &raw[end + 4..];
    let chunked = headers
        .iter()
        .any(|(n, v)| n == "transfer-encoding" && v.eq_ignore_ascii_case("chunked"));
    // Keep any bytes a HEAD response sends so callers can check for an empty body.
    let body = if !head_only && chunked {
        dechunk(rest)
    } else {
        rest.to_vec()
    };
    Some(Reply {
        status,
        headers,
        body,
    })
}

fn dechunk(mut rest: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let line_end = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .expect("a chunk size");
        let size = usize::from_str_radix(
            std::str::from_utf8(&rest[..line_end])
                .expect("utf-8")
                .trim(),
            16,
        )
        .expect("hex size");
        rest = &rest[line_end + 2..];
        if size == 0 {
            return out;
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
}

/// Keeps this process from ever holding a single node change hook, for a
/// test that counts a node's requests while other tests run in the process.
///
/// With one hook installed, a change written through any store reaches it,
/// so a write by a test with no node (a route rig on its own store) made a
/// lone node read its register once more. A second hook, on a store nobody
/// writes, is installed once and held for the life of the process: then a
/// change reaches only the node whose store wrote it.
pub fn no_lone_change_hook() {
    type Held = (Arc<dyn BlobStore>, oss_meta::ChangeHookGuard);
    static HELD: std::sync::OnceLock<Held> = std::sync::OnceLock::new();
    HELD.get_or_init(|| {
        let nobody: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let guard = oss_meta::install_change_hook(&nobody, Arc::new(|_| {}));
        (nobody, guard)
    });
}
/// The segment objects of index `index` in the store at `root`.
pub fn segment_objects(root: &Path, index: &str) -> Vec<String> {
    let mut found = Vec::new();
    // No `segments/` at all: nothing written there (the commit registers
    // may be held elsewhere).
    for shard in std::fs::read_dir(root.join("segments"))
        .into_iter()
        .flatten()
        .flatten()
    {
        if !shard
            .file_name()
            .to_string_lossy()
            .starts_with(&format!("{index}#"))
        {
            continue;
        }
        for entry in std::fs::read_dir(shard.path()).unwrap().flatten() {
            if entry.file_type().unwrap().is_dir()
                && entry.file_name().to_string_lossy().starts_with("t=")
            {
                for blob in std::fs::read_dir(entry.path()).unwrap().flatten() {
                    found.push(blob.path().display().to_string());
                }
            }
        }
    }
    found
}
