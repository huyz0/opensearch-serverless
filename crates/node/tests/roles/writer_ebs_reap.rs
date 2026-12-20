//! docs/specs/ebs-quorum-upkeep U3 (AC-4 at the role): a dead writer whose
//! lease says it may hold quorum log epochs has its `ebs` shard taken by
//! the proactive pass, no write needed; its reaper then forgets the closed
//! epochs (all but the highest) and clears the lease's marker, never while
//! a shard they name is unpublished.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::BlobStore;
use oss_cluster::heads::ShardHeadStore;
use oss_cluster::log_ensemble::Ensembles;
use oss_cluster::{LeaseClock, LeaseConfig, LivenessOracle, Membership, SystemClock};
use oss_format::{EnsembleFragment, EnsembleReplica, NodeLease};
use oss_janitor::node_log::{Collected, Collector};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::writer::{
    DeadLogParts, DeadLogPass, DeadSnapshot, ProactiveConfig as Config, ProactiveTakeover,
};
use oss_node::writer::{StoreCommits, StoreNodeLogs};

use super::writer_ebs_takeover::{
    epochs_of, first_writer, give_quorum_log, head_of, quorum, takeover,
};
use super::writer_takeover::{Cluster, cluster, node_with, registered_term, seq, write};

/// The clock an hour on: node-1's lease has lapsed by it.
struct Later;

impl LeaseClock for Later {
    fn now_millis(&self) -> i64 {
        SystemClock.now_millis().saturating_add(3_600_000)
    }

    fn pause(&self, pause: Duration) {
        SystemClock.pause(pause);
    }
}

fn membership(c: &Cluster, clock: Arc<dyn LeaseClock>) -> Arc<Membership> {
    let store: Arc<dyn BlobStore> = c.store.clone();
    Arc::new(
        Membership::new(
            store,
            "",
            clock,
            LeaseConfig {
                ttl_millis: 30_000,
                max_members: 16,
                conditional_deletes: false,
            },
        )
        .expect("membership"),
    )
}

/// node-1's lease as its process `e1` last wrote it, saying it may hold
/// quorum log epochs.
fn mark_node_one(c: &Cluster) {
    let mut lease = NodeLease::new("node-1", "e1", "a", 0);
    lease.set_roles(["ingest".to_owned()]);
    lease.quorum_log = true;
    membership(c, Arc::new(SystemClock))
        .renew(&lease)
        .expect("renewed");
}

fn heads_of(c: &Cluster, later: &Arc<Membership>) -> ShardHeadStore {
    ShardHeadStore::new(
        c.store.clone(),
        "",
        Arc::new(Later),
        30_000,
        Arc::new(LivenessOracle::new(Arc::clone(later))),
    )
    .expect("heads")
}

fn config() -> Config {
    Config {
        enabled: true,
        reapers: 2,
        max_concurrent: 4,
        pass: Duration::from_secs(60),
        rust_reapers_only: false,
        stagger_millis: 1,
    }
}

#[test]
fn a_dead_writers_quorum_log_is_taken_proactively_then_forgotten_and_its_marker_cleared() {
    let c = cluster();
    let q = quorum();
    // An earlier process of node-1 opened epoch 1 and closed it empty.
    let ensembles = Ensembles::new(&*q.state, "", "node-1").expect("names");
    let fragment = EnsembleFragment {
        first: 0,
        replicas: vec![EnsembleReplica {
            node_id: "node-1".into(),
            incarnation: [1; 16],
        }],
    };
    let read = ensembles.read().expect("reads");
    let read = ensembles.open(&read, [9; 16], fragment).expect("opens");
    ensembles.close(&read, 1, &[9; 16], None).expect("closes");
    let _one = first_writer(&c, &q);
    mark_node_one(&c);
    let (taking, predecessors) = takeover(&c);
    let two = node_with(&c, "node-2", 2, true, Some(taking), None);
    give_quorum_log(&c, &q, "node-2", &two, Some(&predecessors));

    let later = membership(&c, Arc::new(Later));
    let store: Arc<dyn BlobStore> = c.store.clone();
    let heads = heads_of(&c, &later);
    let logs = StoreNodeLogs::new(
        &oss_node::meta_registers::MetaRegisters::default(),
        Arc::clone(&store),
        "",
        "node-2",
        2,
    )
    .sharing(Arc::clone(&predecessors));
    let commits = StoreCommits::new(&Default::default(), Arc::clone(&store), "");
    let clock = || Later.now_millis();
    let collect = |buf: &mut [u8]| {
        Collector::new(
            &later,
            &heads,
            &c.descriptors,
            &logs,
            &commits,
            &clock,
            false,
        )
        .with_quorum(&logs)
        .collect("node-1", buf)
        .expect("collects")
    };
    let mut buf = vec![0u8; 1 << 16];

    // The shard's head is still node-1's and a and b are only in its log.
    assert_eq!(collect(&mut buf), Collected::StillNeeded);
    assert_eq!(
        epochs_of(&q, "node-1"),
        ["1:Closed(None)", "2:Closed(Some(1))"]
    );

    let dead = later.read("node-1").expect("reads").expect("a lease");
    assert!(dead.quorum_log && dead.node_log.is_empty());
    let pass = ProactiveTakeover::new(
        "node-2",
        config(),
        Arc::clone(&two.role),
        Arc::clone(&predecessors),
    );
    let report = pass.pass(&dead);
    assert_eq!((report.named, report.taken), (1, 1), "{report:?}");
    assert_eq!(head_of(&c).owner_node_id.as_deref(), Some("node-2"));
    assert_eq!(
        registered_term(&c),
        2,
        "a and b published under the new term"
    );

    // Epoch 1 goes; epoch 2, the register's highest, stays; the marker
    // goes: by the node's dead-log pass, as its reaper.
    let dead_pass = DeadLogPass::new(
        DeadLogParts {
            registers: Default::default(),
            membership: Arc::clone(&later),
            heads: Arc::new(heads_of(&c, &later)),
            descriptors: Arc::clone(&c.descriptors),
            store: Arc::clone(&store),
            base: String::new(),
            node_id: "node-2".to_owned(),
            term: 2,
            budget: MemoryBudget::new(
                &BudgetConfig::new(256 << 20)
                    .with_pool(Pool::RequestBodies, 64 << 20)
                    .expect("pool"),
            ),
            buffer_bytes: 1 << 16,
            first_wait_millis: 1,
            predecessors: Some(Arc::clone(&predecessors)),
        },
        Box::new(|| Later.now_millis()),
    );
    let live = later.read("node-2").expect("reads").expect("a lease");
    let report = dead_pass.run(
        &DeadSnapshot {
            live: Arc::from(vec![live]),
            dead: vec![dead.clone()],
        },
        false,
    );
    assert_eq!((report.mine, report.collected), (1, 1), "{report:?}");
    assert_eq!(epochs_of(&q, "node-1"), ["2:Closed(Some(1))"]);
    assert!(
        !later
            .read("node-1")
            .expect("reads")
            .expect("kept")
            .quorum_log
    );
    assert_eq!(collect(&mut buf), Collected::Nothing, "nothing left to do");
    assert_eq!(seq(&write(&two.role, "c")), 2);
}
