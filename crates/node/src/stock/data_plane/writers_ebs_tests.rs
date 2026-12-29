//! Tests of an `ebs` index's writers on members in three zones, over one
//! emulated bucket and their own stock transports: a write is
//! acknowledged on the quorum log, a refresh publishes once holders in
//! other zones keep the commit, and a member promoted after the writer is
//! gone reads every acknowledged write and writes on, degraded.

// ARITH: test deadlines and instants a few seconds past now.
#![allow(clippy::arithmetic_side_effects, reason = "test deadlines")]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, Emulator};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::wire::settings::SettingValue;
use oss_transport::client::{Client, ClientConfig};
use oss_transport::server::{Handlers, Server, ServerConfig};

use super::super::super::catalog::marker::Storage;
use super::super::engine::Engine;
use super::super::fence::Fenced;
use super::super::signed::Signed;
use super::super::support::{INDEX, test_state};
use super::super::{Bucket, bucket::Lease};
use super::Writers;
use super::tests::{copy, found, write};
use crate::boot::NodeConfig;

fn budget() -> MemoryBudget {
    let bytes = 64 << 20;
    MemoryBudget::new(
        &BudgetConfig::new(bytes)
            .with_pool(Pool::Transport, bytes)
            .unwrap(),
    )
}

/// A member serving `ebs` in `zone`, whole but for its Java side.
struct Member {
    // Dropped in this order: the writers first, the transport last.
    writers: Writers,
    lease: Lease,
    bucket: Bucket,
    signed: Signed,
    /// Taken to stop the transport before the member drops.
    server: Option<Server>,
    dir: PathBuf,
}

impl Drop for Member {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn config(id: &str, zone: &str, dir: &std::path::Path) -> Arc<NodeConfig> {
    let dir = dir.display().to_string();
    Arc::new(
        NodeConfig::from_lookup(|key| match key {
            "OSS_STORE" => Some("fs".into()),
            "OSS_FS_ROOT" => Some(".".into()),
            "OSS_NODE_ID" => Some(id.into()),
            "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".into()),
            "OSS_LOCAL_COPY_DIR" => Some(dir.clone()),
            "OSS_LOCAL_COPY_BYTES" => Some("67108864".into()),
            "OSS_NODE_ATTR_ZONE" => Some(zone.into()),
            "OSS_EBS_COPY_CONFIRM"
            | "serverless.wal.node_log.quorum.replica.enabled"
            | "serverless.wal.node_log.quorum.enabled" => Some("true".into()),
            _ => None,
        })
        .unwrap(),
    )
}

fn member(store: &Arc<Emulator>, id: &str, zone: &str) -> Member {
    member_as(store, id, zone, &format!("{id}-ephemeral"))
}

/// As [`member`], its process named `ephemeral`.
fn member_as(store: &Arc<Emulator>, id: &str, zone: &str, ephemeral: &str) -> Member {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("stock-ebs-{}-{n}", std::process::id()));
    // A run killed before its members dropped leaves its directories, and
    // a later process may get the same id: start from an empty one.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let config = config(id, zone, &dir);
    let shared = Arc::clone(store) as Arc<dyn BlobStore>;
    let mut handlers = Handlers::new();
    let me = crate::boot::transport::describe(id, ephemeral, "127.0.0.1:0".parse().unwrap());
    let mut server = ServerConfig::new(me, "cluster", 8);
    let signed = Signed::add((&mut handlers, &mut server), &config, (&shared, ephemeral))
        .unwrap()
        .unwrap();
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), server, budget(), handlers).unwrap();
    let bucket = Bucket::over(
        Arc::clone(&config),
        shared,
        (ephemeral, &server.address().to_string()),
    )
    .unwrap();
    let holding = Arc::new(AtomicBool::new(true));
    let client = Arc::new(Client::new(ClientConfig::default(), budget()));
    let mut writers = Writers::over(
        &bucket,
        (Arc::clone(&holding), None),
        Some((&signed, &client)),
    )
    .unwrap();
    writers.hold_tries = 20;
    signed
        .keep(
            &config,
            (&bucket.registers, &bucket.store),
            writers.ebs().map(|ebs| Arc::clone(&ebs.committer)),
        )
        .unwrap();
    let lease = bucket
        .lease(Box::new(|_| {}), holding)
        .advertising(Arc::clone(&signed.replica));
    // The holder reconciles its record off the start: until it keeps the
    // writer's own copies, an ebs primary is refused as not ready.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !writers
        .role
        .copy_gates()
        .is_some_and(|gates| gates.can_keep_taken())
    {
        assert!(Instant::now() < deadline, "the holder never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    // A holder measures the real filesystem under its copies, and past the
    // flood stage (95% by default) refuses every copy, so a run on a nearly
    // full disk failed "too few holders confirmed the commit's files". The
    // members take their disk as empty; holder_room tests that refusal.
    writers
        .searcher
        .local_copies()
        .expect("local copies")
        .assume_free(Some(u64::MAX));
    Member {
        writers,
        lease,
        bucket,
        signed,
        server: Some(server),
        dir,
    }
}

/// Waits for every member's replica to open, renews each lease so it
/// says so, and has every member read the others'.
fn announce(members: &[&Member]) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !members.iter().all(|m| m.signed.replica.advertises()) {
        assert!(Instant::now() < deadline, "a replica never opened");
        std::thread::sleep(Duration::from_millis(20));
    }
    for m in members {
        m.lease
            .renew_if_due(Instant::now() + m.bucket.config.renew_every() * 2);
    }
    for m in members {
        m.bucket.membership.refresh().unwrap();
    }
}

/// The recorded state, its `logs` index marked ebs and the recording's
/// write block lifted, listing `members`.
fn ebs_on(members: &[&str]) -> ClusterState {
    let mut state = test_state(20, members[0], &[]);
    for name in &members[1..] {
        let mut node = state.nodes.nodes.get(members[0]).unwrap().clone();
        node.id = (*name).to_owned();
        node.name = (*name).to_owned();
        node.ephemeral_id = format!("{name}-ephemeral");
        state.nodes.nodes.insert((*name).to_owned(), node);
    }
    let mut index = std::sync::Arc::unwrap_or_clone(state.metadata.indices.remove(INDEX).unwrap());
    index.settings.0.remove("index.blocks.write");
    index.settings.0.insert(
        Storage::Ebs.marker().to_owned(),
        SettingValue::String("true".into()),
    );
    index.version += 1;
    index.settings_version += 1;
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
    state.metadata.version += 1;
    state
}

/// Refreshes the shard on `writers` until holders keep the commit.
fn refreshed(writers: &Writers, state: &ClusterState) {
    let shard = copy(state, true).shard;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match writers.refresh(&shard) {
            Ok(()) => return,
            Err(e) => {
                assert!(Instant::now() < deadline, "never published: {e:?}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

// docs/specs/stock-ebs AC-9
#[test]
fn an_ebs_primary_acknowledges_on_the_quorum_log_and_a_promoted_member_reads_every_write() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let one = member(&store, "member-1", "az1");
    let two = member(&store, "member-2", "az2");
    let three = member(&store, "member-3", "az3");
    // A second member in az3: once az1's writer is gone, a degraded epoch
    // keeps both its peers there.
    let four = member(&store, "member-4", "az3");
    announce(&[&one, &two, &three, &four]);
    let state = ebs_on(&["member-1", "member-2", "member-3", "member-4"]);
    // Copies span the members' `zone`: an awareness naming another
    // attribute refuses the copy.
    let mut racked = state.clone();
    racked.metadata.persistent_settings.0.insert(
        "cluster.routing.allocation.awareness.attributes".to_owned(),
        SettingValue::String("rack".to_owned()),
    );
    let refused = one.writers.open(&racked, &copy(&racked, true)).unwrap_err();
    assert!(refused.contains("[rack]"), "{refused}");
    one.writers.open(&state, &copy(&state, true)).unwrap();
    two.writers.open(&state, &copy(&state, false)).unwrap();
    three.writers.open(&state, &copy(&state, false)).unwrap();
    assert!(write(&one.writers, "a").failure.is_none());
    assert!(found(&one.writers, "a"));
    let quorum = one.writers.role.quorum_log_stats().unwrap();
    assert!(
        quorum.landed >= 1,
        "acknowledged on the quorum log: {quorum:?}"
    );
    refreshed(&one.writers, &state);
    // Published only once holders in other zones keep the commit.
    let held = |m: &Member| {
        let copies = m.writers.searcher.local_copies().unwrap();
        copies
            .held_shards()
            .iter()
            .any(|(shard, index)| shard.ends_with("/0") && index.as_deref() == Some(INDEX))
    };
    assert!(held(&one), "the writer keeps its own copy");
    assert!(
        [&two, &three, &four].iter().filter(|m| held(m)).count() >= 1,
        "a holder in another zone keeps the commit"
    );
    // Nothing of the shard but its commit register is in the bucket: no
    // segment file, no write log.
    let mut keys = Vec::new();
    // LIST: a test's look at every key the bucket holds.
    store
        .list_prefix("", None, 1000, &mut |key: &str, _| {
            keys.push(key.to_owned())
        })
        .unwrap();
    let data: Vec<&String> = keys
        .iter()
        .filter(|k| !k.starts_with("cluster/") && !k.starts_with("shards/"))
        .filter(|k| !k.ends_with("/manifest"))
        .collect();
    assert!(data.is_empty(), "{data:?}");
    // Written after the publish: kept only on the quorum log.
    assert!(write(&one.writers, "b").failure.is_none());
    // The writer is cut off without closing its copy; the state lists the
    // others, and member-2 is promoted.
    let after = ebs_on(&["member-2", "member-3", "member-4"]);
    two.writers.promote(&after, &copy(&after, true)).unwrap();
    assert!(found(&two.writers, "a"), "the published write is read");
    assert!(found(&two.writers, "b"), "the logged write is replayed");
    // The old writer, still running, acknowledges nothing more.
    let fenced = write(&one.writers, "late");
    assert!(fenced.failure.is_some(), "{fenced:?}");
    assert!(!found(&two.writers, "late"));
    drop(one);
    let c = write(&two.writers, "c");
    assert!(c.failure.is_none(), "written on, degraded: {c:?}");
    let degraded = two.writers.role.quorum_log_stats().unwrap();
    assert!(degraded.landed >= 1, "{degraded:?}");
    assert!(found(&two.writers, "c"));
}

// docs/specs/stock-ebs AC-15
#[test]
fn a_member_closing_its_ebs_writer_before_its_transport_leaves_the_next_one_every_write() {
    let store = Arc::new(Emulator::new(1 << 30, 13));
    let one = member(&store, "member-1", "az1");
    let mut two = member(&store, "member-2", "az2");
    let three = member(&store, "member-3", "az3");
    let four = member(&store, "member-4", "az3");
    let five = member(&store, "member-5", "az2");
    announce(&[&one, &two, &three, &four, &five]);
    let state = ebs_on(&["member-1", "member-2", "member-3", "member-4", "member-5"]);
    one.writers.open(&state, &copy(&state, true)).unwrap();
    for m in [&two, &three, &four, &five] {
        m.writers.open(&state, &copy(&state, false)).unwrap();
    }
    assert!(write(&one.writers, "a").failure.is_none());
    refreshed(&one.writers, &state);
    assert!(write(&one.writers, "b").failure.is_none());
    // The first writer is lost; member-2 takes over, publishes and writes.
    drop(one);
    let after = ebs_on(&["member-2", "member-3", "member-4", "member-5"]);
    two.writers.promote(&after, &copy(&after, true)).unwrap();
    assert!(write(&two.writers, "c").failure.is_none());
    refreshed(&two.writers, &after);
    assert!(write(&two.writers, "d").failure.is_none());
    // member-2 stops as `stock::Running` drops: its copies closed while its
    // transport serves the holders' reads, then the transport.
    two.writers.close(&copy(&after, true).shard);
    drop(two.server.take());
    let last = ebs_on(&["member-3", "member-4", "member-5"]);
    three.writers.promote(&last, &copy(&last, true)).unwrap();
    for id in ["a", "b", "c", "d"] {
        assert!(found(&three.writers, id), "{id} is read after the stop");
    }
}

// docs/specs/stock-ebs AC-18
#[test]
fn an_ebs_write_with_too_few_zones_up_is_refused_as_unavailable() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let one = member(&store, "member-1", "az1");
    let two = member(&store, "member-2", "az2");
    announce(&[&one, &two]);
    // docs/specs/stock-ebs AC-19: a stop closes several `ebs` copies at
    // once, each of which may wait on holders copying its commit.
    assert!(
        one.writers.closes_at_once() >= 8,
        "{}",
        one.writers.closes_at_once()
    );
    let state = ebs_on(&["member-1", "member-2"]);
    one.writers.open(&state, &copy(&state, true)).unwrap();
    two.writers.open(&state, &copy(&state, false)).unwrap();
    let refused = write(&one.writers, "a");
    let why = refused.failure.as_deref().expect("refused");
    assert!(!refused.conflict && !refused.retryable, "{refused:?}");
    // Unavailable, not a bad request: the item is the writer's 503, and
    // the stock answer reads the mark as `UnavailableShardsException`.
    assert!(
        why.ends_with(crate::cluster_owner::UNAVAILABLE_MARK),
        "{why}"
    );
}

// docs/specs/stock-ebs AC-20
#[test]
fn a_writer_lost_after_a_publish_its_holders_could_not_read_leaves_the_next_one_every_write() {
    let store = Arc::new(Emulator::new(1 << 30, 13));
    let one = member(&store, "member-1", "az1");
    let mut two = member(&store, "member-2", "az2");
    let three = member(&store, "member-3", "az3");
    let four = member(&store, "member-4", "az3");
    let five = member(&store, "member-5", "az2");
    // Two members left in az2 once member-2 is gone: a writer in az3
    // writes on, degraded, over both.
    let six = member(&store, "member-6", "az2");
    announce(&[&one, &two, &three, &four, &five, &six]);
    let all = [
        "member-1", "member-2", "member-3", "member-4", "member-5", "member-6",
    ];
    let state = ebs_on(&all);
    one.writers.open(&state, &copy(&state, true)).unwrap();
    for m in [&two, &three, &four, &five, &six] {
        m.writers.open(&state, &copy(&state, false)).unwrap();
    }
    assert!(write(&one.writers, "a").failure.is_none());
    refreshed(&one.writers, &state);
    assert!(write(&one.writers, "b").failure.is_none());
    drop(one);
    let after = ebs_on(&all[1..]);
    two.writers.promote(&after, &copy(&after, true)).unwrap();
    assert!(write(&two.writers, "c").failure.is_none());
    refreshed(&two.writers, &after);
    assert!(write(&two.writers, "d").failure.is_none());
    // member-2's transport stops first, as in a partition: its close asks
    // holders to keep a commit they cannot read from it, which fails and
    // leaves their sets over that generation unfinished. Then it is lost.
    drop(two.server.take());
    two.writers.close(&copy(&after, true).shard);
    drop(two);
    let last = ebs_on(&all[2..]);
    three.writers.promote(&last, &copy(&last, true)).unwrap();
    for id in ["a", "b", "c", "d"] {
        assert!(found(&three.writers, id), "{id} is read after the loss");
    }
    // The new writer publishes and writes on, and the next one promoted
    // after it reads everything too.
    let e = write(&three.writers, "e");
    assert!(e.failure.is_none(), "{e:?}");
    refreshed(&three.writers, &last);
    assert!(write(&three.writers, "f").failure.is_none());
    let next = ebs_on(&all[3..]);
    drop(three);
    four.writers.promote(&next, &copy(&next, true)).unwrap();
    for id in ["a", "b", "c", "d", "e", "f"] {
        assert!(
            found(&four.writers, id),
            "{id} is read after the second loss"
        );
    }
}

#[path = "own_quorum_tests.rs"]
mod own_quorum;
