//! docs/specs/node-inherited-epochs: a node restarted under the same id
//! settles the S3 write-log epochs its earlier process left in its lease.

use crate::dead_rig;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dead_rig::{MAPPING, Process, Running, info, node, process_of, write};
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_cluster::heads::ShardHeadStore;
use oss_cluster::{LeaseClock, LivenessOracle, SystemClock};
use oss_format::{IndexRecord, NodeLogEpoch};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_meta::{DeleteMode, DescriptorStore};
use oss_node::writer::dead_log_pass::{InheritedCover, InheritedParts, InheritedReport};
use oss_node::writer::{DeadLogParts, DeadLogPass, DeadSnapshot, Takeover};
use oss_writer::log::NodeLogStore;

/// The cover's first wait, ten minutes.
const FIRST_WAIT: i64 = 600_000;

struct Rig {
    store: Arc<Emulator>,
    descriptors: Arc<DescriptorStore>,
    /// The earlier process of node-1, which wrote and stopped.
    earlier: Running,
}

/// An index and node-1's first process, which writes `a` and publishes it,
/// then writes each of `unpublished`.
fn rig(unpublished: &[&str]) -> Rig {
    let store = Arc::new(Emulator::new(64 << 20, 1));
    let dynstore: Arc<dyn BlobStore> = store.clone();
    let descriptors = Arc::new(
        DescriptorStore::new(Arc::clone(&dynstore), "", DeleteMode::Tombstone)
            .expect("descriptors"),
    );
    let mut record = IndexRecord::new("logs", "u1", 1);
    record.mapping = Some(std::borrow::Cow::Borrowed(MAPPING));
    descriptors
        .create(&record, 1, &mut vec![0u8; 1 << 16])
        .expect("created");
    let earlier = process(&store, &descriptors, "e1", 1, Vec::new());
    assert_eq!(write(&earlier.role, "a"), 0);
    earlier.role.refresh(&info(), 0).expect("published");
    for id in unpublished {
        write(&earlier.role, id);
    }
    Rig {
        store,
        descriptors,
        earlier,
    }
}

fn process(
    store: &Arc<Emulator>,
    descriptors: &Arc<DescriptorStore>,
    eph: &str,
    term: u64,
    inherited: Vec<NodeLogEpoch>,
) -> Running {
    let takeover = Takeover::from_leases(
        &oss_node::meta_registers::MetaRegisters::default(),
        store.clone(),
        "",
        "node-1",
        i64::try_from(term).expect("small"),
        1 << 20,
    );
    let process = Process {
        id: "node-1",
        eph,
        term,
        later: false,
        inherited,
    };
    process_of(store, descriptors, &process, Some(takeover))
}

/// node-1's lease as it stands.
fn lease_epochs(running: &Running) -> Vec<NodeLogEpoch> {
    running
        .membership
        .read("node-1")
        .expect("reads")
        .expect("enrolled")
        .node_log
}

/// The second process of node-1, inheriting what the lease names, with its
/// lease written, and the pass covering it on a clock the test moves.
fn restarted(r: &Rig, eph: &str) -> (Running, DeadLogPass, Arc<AtomicI64>) {
    let inherited = lease_epochs(&r.earlier);
    assert_eq!(inherited.len(), 1, "the earlier process's epoch");
    let later = process(&r.store, &r.descriptors, eph, 2, inherited);
    later.keeper.renew(&later.committer).expect("lease written");
    let now = Arc::new(AtomicI64::new(SystemClock.now_millis()));
    let clock = Arc::clone(&now);
    let dynstore: Arc<dyn BlobStore> = r.store.clone();
    let heads = Arc::new(
        ShardHeadStore::new(
            Arc::clone(&dynstore),
            "",
            Arc::new(SystemClock),
            30_000,
            Arc::new(LivenessOracle::new(Arc::clone(&later.membership))),
        )
        .expect("heads"),
    );
    let pass = DeadLogPass::new(
        DeadLogParts {
            registers: Default::default(),
            membership: Arc::clone(&later.membership),
            heads,
            descriptors: Arc::clone(&r.descriptors),
            store: dynstore,
            base: String::new(),
            node_id: "node-1".to_owned(),
            term: 2,
            budget: MemoryBudget::new(
                &BudgetConfig::new(256 << 20)
                    .with_pool(Pool::RequestBodies, 64 << 20)
                    .expect("pool"),
            ),
            buffer_bytes: 1 << 16,
            first_wait_millis: 1_000,
            predecessors: None,
        },
        Box::new(move || clock.load(Ordering::SeqCst)),
    )
    .with_inherited(InheritedCover::new(InheritedParts {
        role: Arc::clone(&later.role),
        keeper: Arc::clone(&later.keeper),
        committer: Arc::clone(&later.committer),
        membership: Arc::clone(&later.membership),
        node_id: "node-1".to_owned(),
        ephemeral: eph.to_owned(),
        term: 2,
    }));
    (later, pass, now)
}

fn nothing_dead() -> DeadSnapshot {
    DeadSnapshot {
        live: Arc::from(Vec::new()),
        dead: Vec::new(),
    }
}

fn run(pass: &DeadLogPass) -> Option<InheritedReport> {
    pass.run(&nothing_dead(), false).inherited
}

/// Whether slot 0 of epoch 1, the earlier process's first, is still there.
fn first_slot(r: &Rig) -> bool {
    let log = NodeLogStore::new(r.store.clone(), "", "node-1").expect("names");
    r.store
        .head(&log.key(1, 0).expect("key"))
        .expect("heads")
        .is_some()
}

fn requests(store: &Emulator) -> u64 {
    [
        S3Op::Get,
        S3Op::GetRange,
        S3Op::Head,
        S3Op::Put,
        S3Op::List,
        S3Op::Delete,
    ]
    .into_iter()
    .map(|op| store.meter().count(op))
    .sum()
}

#[test]
fn a_published_epoch_goes_without_a_take_though_the_earlier_process_holds_the_head() {
    let r = rig(&[]);
    assert!(first_slot(&r));
    let (later, pass, _) = restarted(&r, "e2");
    let report = run(&pass).expect("due on the first pass");
    assert!(report.published && report.forgotten, "{report:?}");
    assert_eq!((report.taken, report.take_failed), (0, 0), "nothing taken");
    assert!(later.keeper.inherited().is_empty());
    assert!(
        lease_epochs(&later).iter().all(|e| e.epoch != 1),
        "the lease was written without it"
    );
    assert!(!first_slot(&r), "its slots are gone");

    // Nothing inherited: no try and no request.
    let before = requests(&r.store);
    assert_eq!(run(&pass), None);
    assert_eq!(requests(&r.store), before);
}

#[test]
fn an_unpublished_record_is_taken_then_its_epoch_goes_once_published() {
    let r = rig(&["b"]);
    let (later, pass, now) = restarted(&r, "e2");
    let report = run(&pass).expect("due on the first pass");
    assert!(!report.published && !report.forgotten, "{report:?}");
    assert_eq!(report.taken, 1, "the earlier process's head taken");
    assert_eq!(later.keeper.inherited().len(), 1, "still named");
    assert!(first_slot(&r));

    // Waiting: nothing tried before the first wait is out.
    assert_eq!(run(&pass), None);
    // The take replayed a and b, and the process writes on after it.
    assert_eq!(write(&later.role, "c"), 2, "a and b replayed");
    later.role.refresh(&info(), 0).expect("published");
    now.fetch_add(FIRST_WAIT, Ordering::SeqCst);
    let report = run(&pass).expect("due after the wait");
    assert!(report.published && report.forgotten, "{report:?}");
    assert!(later.keeper.inherited().is_empty());
    assert!(!first_slot(&r));
}

#[test]
fn a_failed_delete_keeps_the_epoch_named_for_the_next_try() {
    let r = rig(&[]);
    let (later, pass, now) = restarted(&r, "e2");
    r.store.fail_next(S3Op::Delete, 1);
    let report = run(&pass).expect("due");
    assert!(report.published && !report.forgotten, "{report:?}");
    assert!(report.failed.is_some());
    assert_eq!(later.keeper.inherited().len(), 1, "the lease still owes it");
    now.fetch_add(FIRST_WAIT, Ordering::SeqCst);
    assert!(run(&pass).expect("due again").forgotten);
    assert!(!first_slot(&r));
}

#[test]
fn a_newer_process_of_the_id_leaves_the_epochs_to_itself() {
    let r = rig(&["b"]);
    let (older, pass, _) = restarted(&r, "e2");
    // A third process of node-1 inherits the same epochs and writes the lease.
    let mut named = lease_epochs(&older);
    named.retain(|e| e.epoch == 1);
    let newer = process(&r.store, &r.descriptors, "e3", 3, named);
    newer.keeper.renew(&newer.committer).expect("lease written");
    let report = run(&pass).expect("due");
    // Not even the shard the earlier process holds is taken.
    assert_eq!((report.taken, report.forgotten), (0, false), "{report:?}");
    assert!(report.failed.expect("why").contains("no longer holds"));
    assert!(first_slot(&r), "nothing deleted");
    assert_eq!(older.keeper.inherited().len(), 1);
}

#[test]
fn a_dry_run_leaves_the_inherited_epochs_alone() {
    let r = rig(&[]);
    let (later, pass, _) = restarted(&r, "e2");
    assert_eq!(pass.run(&nothing_dead(), true).inherited, None);
    assert_eq!(later.keeper.inherited().len(), 1);
    assert!(first_slot(&r));
}

#[test]
fn a_shard_another_node_took_over_settles_the_epoch_without_a_take() {
    let r = rig(&["b"]);
    let (later, pass, _) = restarted(&r, "e2");
    // node-2 takes the shard, replaying a and b, and holds its head.
    let two = node(
        &r.store,
        &r.descriptors,
        "node-2",
        1,
        false,
        Some(Takeover::from_leases(
            &oss_node::meta_registers::MetaRegisters::default(),
            r.store.clone(),
            "",
            "node-2",
            1,
            1 << 20,
        )),
    );
    assert_eq!(write(&two, "c"), 2, "node-2 replayed a and b");
    let report = run(&pass).expect("due");
    assert!(report.published && report.forgotten, "{report:?}");
    assert_eq!((report.taken, report.take_failed), (0, 0), "nothing taken");
    assert!(later.keeper.inherited().is_empty());
    assert!(!first_slot(&r));
}
