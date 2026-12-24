//! The by-query and reindex rig: a writer role and server over the emulator
//! with two indexes held here and the search half faked.

// ARITH: offsets into a reply are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use crate::support;

use std::net::TcpListener;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_coordinator::docs::by_query::Hit;
use oss_format::{NodeLogEpoch, ShardKey};
use oss_mem::MemoryBudget;
use oss_node::by_query::{ByQueryService, ShardMatches, Tasks};
use oss_node::doc_route::{self, DocService};
use oss_node::writer::{Routes, WriterRole};
use oss_rest::{Admission, Guard, Identity, RestError, Router, Server, Verdict};
use oss_writer::bulk::BulkBudget;
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned};
use oss_writer::log::{
    CommitterConfig, EpochLease, NodeLogCommitter, NodeLogStore, Refusal, ShardAdmission,
};
use oss_writer::mapping::Mapping;

struct Lease;

impl EpochLease for Lease {
    fn record(&self, _: &[NodeLogEpoch]) -> Result<(), Refusal> {
        Ok(())
    }
}

struct Admit;

impl ShardAdmission for Admit {
    fn admit(&self, _: &ShardKey, _: i64, _: u64) -> Result<(), Refusal> {
        Ok(())
    }
}

/// Two indexes, `docs` and `dest`, of one shard each held here; any other
/// name is unknown.
struct Local(u32);

fn info_shards(name: &str, shards: u32) -> IndexInfo {
    IndexInfo {
        name: name.into(),
        uuid: format!("{name}-uuid"),
        shards,
        layout: None,
        partition_size: 1,
        routing_shards: shards,
        routing_required: false,
        write_block: Default::default(),
        read_block: false,
        split_max_bytes: None,
        min_copies: None,
        spare: None,
        copy_gate: None,
        quorum_logged: false,
        caps: oss_format::EngineCaps::HYBRID,
        default_pipeline: None,
        final_pipeline: None,
        merge: Default::default(),
    }
}

impl Routes for Local {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        (name == "docs" || name == "dest").then(|| info_shards(name, self.0))
    }

    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        Owner::Local
    }

    fn forward(&self, _: &str, _: &IndexInfo, _: u32, group: &[Planned<'_>]) -> Vec<ItemResult> {
        unreachable!("every shard is local: {}", group.len())
    }
}

/// The search half: the hits the test says match, and the queries asked.
#[derive(Default)]
pub(crate) struct Matches {
    pub(crate) hits: Mutex<Vec<Hit>>,
    /// When set, a shard's search sees only its own hits; the `hits` otherwise.
    pub(crate) by_shard: Mutex<Option<std::collections::HashMap<u32, Vec<Hit>>>>,
    /// The shards searched, in the order first asked; and the most walks in
    /// a search at once.
    pub(crate) searched: Mutex<Vec<u32>>,
    /// Each page search takes this long, counting how many run at once.
    pub(crate) page_delay: Mutex<Duration>,
    active: std::sync::atomic::AtomicUsize,
    pub(crate) most_active: std::sync::atomic::AtomicUsize,
    pub(crate) queries: Mutex<Vec<String>>,
    gate: Mutex<MatchGate>,
    opened: Condvar,
}

#[derive(Default)]
struct MatchGate {
    closed: bool,
    entered: bool,
}

impl Matches {
    /// Holds every walk at its first search until [`Matches::open`].
    pub(crate) fn close(&self) {
        *self.gate.lock().unwrap() = MatchGate {
            closed: true,
            entered: false,
        };
    }

    /// Lets the held walks go.
    pub(crate) fn open(&self) {
        self.gate.lock().unwrap().closed = false;
        self.opened.notify_all();
    }

    /// Whether a walk entered the closed gate before the deadline.
    pub(crate) fn wait_until_entered(&self, timeout: Duration) -> bool {
        let (gate, _) = self
            .opened
            .wait_timeout_while(self.gate.lock().unwrap(), timeout, |gate| !gate.entered)
            .unwrap();
        gate.closed && gate.entered
    }
}

impl Matches {
    fn hits_of(&self, shard: u32) -> Vec<Hit> {
        match self.by_shard.lock().unwrap().as_ref() {
            Some(map) => map.get(&shard).cloned().unwrap_or_default(),
            None => self.hits.lock().unwrap().clone(),
        }
    }
}

impl ShardMatches for Matches {
    fn newest(&self, _: &str, shard: u32, query: &str) -> Result<Option<i64>, RestError> {
        let mut closed = self.gate.lock().unwrap();
        closed.entered = true;
        self.opened.notify_all();
        while closed.closed {
            closed = self.opened.wait(closed).unwrap();
        }
        drop(closed);
        self.queries.lock().unwrap().push(query.to_owned());
        self.searched.lock().unwrap().push(shard);
        Ok(self.hits_of(shard).iter().map(|h| h.seq_no).max())
    }

    fn page(
        &self,
        _: &str,
        shard: u32,
        _: &str,
        up_to: i64,
        after: Option<i64>,
        size: usize,
    ) -> Result<Vec<Hit>, RestError> {
        use std::sync::atomic::Ordering::SeqCst;
        let delay = *self.page_delay.lock().unwrap();
        let now = self.active.fetch_add(1, SeqCst) + 1;
        self.most_active.fetch_max(now, SeqCst);
        std::thread::sleep(delay);
        self.active.fetch_sub(1, SeqCst);
        let mut hits: Vec<Hit> = self
            .hits_of(shard)
            .iter()
            .filter(|h| h.seq_no <= up_to && after.is_none_or(|a| h.seq_no > a))
            .cloned()
            .collect();
        hits.sort_by_key(|h| h.seq_no);
        hits.truncate(size);
        Ok(hits)
    }
}

pub(crate) struct Rig {
    pub(crate) tasks: Arc<Tasks>,
    pub(crate) store: Arc<Emulator>,
    pub(crate) server: Server,
    pub(crate) matches: Arc<Matches>,
}

pub(crate) fn rig() -> Rig {
    rig_as("node-1")
}

/// A rig whose node is called `node`.
pub(crate) fn rig_as(node: &str) -> Rig {
    build(node, None)
}

/// A rig that resolves a script named by `id` through `scripts`.
pub(crate) fn rig_scripts(scripts: Arc<dyn oss_reader::stored_scripts::StoredScripts>) -> Rig {
    build("node-1", Some(scripts))
}

/// A rig whose reindex reads `settings`, and whose writes go through `limiter`.
pub(crate) fn rig_reindex(
    settings: oss_node::by_query::ReindexSettings,
    limiter: Option<oss_writer::admission::WriteLimiter>,
) -> Rig {
    build_with("node-1", None, Some(settings), limiter)
}

fn build(node: &str, scripts: Option<Arc<dyn oss_reader::stored_scripts::StoredScripts>>) -> Rig {
    // Every other test of the rig keeps the earlier one-write-a-hit reindex.
    let one_at_a_time = oss_node::by_query::ReindexSettings {
        bulk_docs: 1,
        ..Default::default()
    };
    build_with(node, scripts, Some(one_at_a_time), None)
}

fn build_with(
    node: &str,
    scripts: Option<Arc<dyn oss_reader::stored_scripts::StoredScripts>>,
    settings: Option<oss_node::by_query::ReindexSettings>,
    limiter: Option<oss_writer::admission::WriteLimiter>,
) -> Rig {
    build_sharded(node, scripts, (settings, limiter), 1)
}

/// A rig whose two indexes hold `shards` shards each.
pub(crate) fn rig_sliced(settings: oss_node::by_query::ReindexSettings, shards: u32) -> Rig {
    build_sharded("node-1", None, (Some(settings), None), shards)
}

/// The shard of the rig's `docs` index that holds `id`.
pub(crate) fn shard_of(id: &str, shards: u32) -> u32 {
    info_shards("docs", shards)
        .routing()
        .expect("routing")
        .shard_for(id, None)
        .expect("a shard")
}

fn build_sharded(
    node: &str,
    scripts: Option<Arc<dyn oss_reader::stored_scripts::StoredScripts>>,
    (settings, limiter): (
        Option<oss_node::by_query::ReindexSettings>,
        Option<oss_writer::admission::WriteLimiter>,
    ),
    shards: u32,
) -> Rig {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let log =
        NodeLogStore::new(Arc::clone(&store) as Arc<dyn BlobStore>, "", "node-1").expect("names");
    let committer = Arc::new(NodeLogCommitter::new(
        log,
        7,
        Box::new(Arc::new(Lease)),
        Box::new(Arc::new(Admit)),
        CommitterConfig {
            window: Duration::from_millis(0),
            ..CommitterConfig::default()
        },
    ));
    let role = Arc::new(WriterRole::new(committer, Arc::new(Local(shards))));
    if let Some(limiter) = limiter {
        assert!(role.set_write_limiter(limiter));
    }
    for name in ["docs", "dest"] {
        for shard in 0..shards {
            role.open_shard(
                &info_shards(name, shards),
                shard,
                3,
                Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping"),
            )
            .expect("opens");
        }
    }
    let budget = MemoryBudget::new(&support::budget_config());
    let matches = Arc::new(Matches::default());
    let docs = Arc::new(DocService::new(Arc::clone(&role), [0; 6]));
    let gets = Arc::new(oss_node::get_route::GetService::new(Arc::clone(&role)));
    let tasks = Arc::new(Tasks::new(node, &budget, 1_000));
    let mut service = ByQueryService::new(
        role,
        Arc::clone(&matches) as Arc<dyn ShardMatches>,
        BulkBudget::new(1 << 20, 4),
        [0; 6],
        Arc::clone(&tasks),
    );
    if let Some(scripts) = scripts {
        service = service.with_scripts(scripts);
    }
    if let Some(settings) = settings {
        service = service.with_reindex_settings(Arc::new(move || settings));
    }
    let by_query = Arc::new(service);
    let router =
        doc_route::routes(Router::new().with_guard(Arc::new(NamedGuard)), docs).expect("routes");
    let router = oss_node::get_route::routes(router, gets).expect("routes");
    let router = oss_node::by_query::routes(router, by_query).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig {
        tasks,
        store,
        server,
        matches,
    }
}

pub(crate) fn call(r: &Rig, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(
        r.server.local_addr(),
        method,
        target,
        body.map(str::as_bytes),
    )
}

/// Indexes `id`, and answers the hit a search would have seen.
pub(crate) fn put(r: &Rig, id: &str) -> Hit {
    put_body(r, id, r#"{"n":1}"#)
}

/// Writes `body` as `id` of the source index and returns its hit.
pub(crate) fn put_body(r: &Rig, id: &str, body: &str) -> Hit {
    let reply = call(r, "PUT", &format!("/docs/_doc/{id}"), Some(body));
    assert!(
        reply.status == 200 || reply.status == 201,
        "{}",
        reply.text()
    );
    let text = reply.text();
    let after = |key: &str| {
        let at = text.find(key).expect(key) + key.len();
        text[at..]
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .expect("digits")
            .parse::<i64>()
            .expect("number")
    };
    Hit {
        id: id.to_owned(),
        seq_no: after(r#""_seq_no":"#),
        primary_term: after(r#""_primary_term":"#),
    }
}

pub(crate) fn gone(r: &Rig, id: &str) -> bool {
    call(r, "DELETE", &format!("/docs/_doc/{id}"), None)
        .text()
        .contains("not_found")
}

pub(crate) const QUERY: &str = r#"{"query":{"match":{"n":1}}}"#;

pub(crate) fn source_of(r: &Rig, id: &str) -> String {
    call(r, "GET", &format!("/docs/_doc/{id}"), None).text()
}

/// Every blob request the store has seen.
pub(crate) fn requests(r: &Rig) -> u64 {
    S3Op::ALL.iter().map(|op| r.store.meter().count(*op)).sum()
}

/// Admits every request; one sent with `authorization: X-User <name>` acts as
/// that user, one without acts as nobody.
struct NamedGuard;

impl Guard for NamedGuard {
    fn admit(&self, req: &Admission<'_>) -> Verdict {
        Verdict::Allow(
            req.authorization()
                .and_then(|a| a.strip_prefix("X-User "))
                .map(|name| Identity::stored(Arc::from(name))),
        )
    }
}

/// [`call`] as the user `name`.
pub(crate) fn call_as(
    r: &Rig,
    name: &str,
    method: &str,
    target: &str,
    body: Option<&str>,
) -> support::Reply {
    support::request_as(
        r.server.local_addr(),
        method,
        target,
        body.map(str::as_bytes),
        Some(&format!("raw:X-User {name}")),
    )
}
