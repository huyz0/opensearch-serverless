//! docs/specs/placement-warm-move: a shard handed to this node is opened
//! from one head read and no swap, from its standby when the commit builds
//! on it, and otherwise from the whole commit; a head this node did not get
//! by a hand-over is taken as before.

#![allow(clippy::disallowed_methods)]
// ARITH: test arithmetic on terms and counts; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "hand_back_support/mod.rs"]
mod hand_back;
#[path = "writer_adopt/word.rs"]
mod word;

use std::sync::Arc;

use hand_back::support::*;
use hand_back::*;
use oss_blob::{BlobStore, S3Op};
use oss_cluster::heads::{ShardHeadStore, shard_head_key};
use oss_cluster::{LeaseClock, LeaseConfig, LivenessOracle, Membership, SystemClock};
use oss_format::{CommitManifest, ShardHead, ShardRef};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::writer::Takeover;
use oss_writer::bulk::{IndexInfo, ItemResult};

const AT: ShardRef<'static> = ShardRef {
    index: "a",
    uuid: "ua",
    shard: 0,
};

fn budget() -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(1 << 30)
            .with_pool(Pool::OpenIndexes, 64 << 20)
            .expect("fits"),
    )
}

fn heads(c: &Cluster) -> ShardHeadStore {
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    let config = LeaseConfig {
        ttl_millis: 30_000,
        max_members: 16,
        conditional_deletes: false,
    };
    let membership = Arc::new(Membership::new(c.io(), "", Arc::clone(&clock), config).expect("m"));
    ShardHeadStore::new(
        c.io(),
        "",
        clock,
        30_000,
        Arc::new(LivenessOracle::new(membership)),
    )
    .expect("heads")
}

fn head(c: &Cluster) -> (ShardHead, u64) {
    let mut buf = vec![0u8; 1 << 16];
    let read = c
        .store
        .read_register(&shard_head_key("", "a", 0), &mut buf)
        .expect("reads")
        .expect("a head");
    (
        ShardHead::parse(&buf[..read.len]).expect("parses"),
        read.generation,
    )
}

/// The commit register's manifest term and generation.
fn register(c: &Cluster) -> (u64, u64) {
    let mut buf = vec![0u8; 1 << 20];
    let read = c
        .store
        .read_register(&AT.manifest_key("").expect("key"), &mut buf)
        .expect("reads")
        .expect("a commit");
    let term = CommitManifest::parse(&buf[..read.len])
        .expect("parses")
        .term;
    (term, read.generation)
}

fn plant(c: &Cluster, head: &ShardHead) {
    let (_, generation) = self::head(c);
    c.store
        .swap_register(
            &shard_head_key("", "a", 0),
            generation,
            &head.to_bytes().expect("bytes"),
        )
        .expect("swaps");
}

fn counts(c: &Cluster) -> Vec<u64> {
    S3Op::ALL
        .iter()
        .map(|op| c.store.meter().count(*op))
        .collect()
}

fn spent(c: &Cluster, before: &[u64], op: S3Op) -> u64 {
    let at = S3Op::ALL.iter().position(|o| *o == op).expect("an op");
    c.store.meter().count(op) - before[at]
}

/// node-1 holding index `a` with doc `1` published; node-2 holding nothing,
/// able to take a shard over, its standbys charged to `pool` when given one.
fn rig(pool: Option<&MemoryBudget>) -> (Cluster, Node, Node, IndexInfo) {
    let (c, one) = writing(&["a".to_owned()], false);
    let info = one.role.index_info("a").expect("index a");
    one.role.refresh(&info, 0).expect("publishes");
    let store: Arc<dyn BlobStore> = c.store.clone();
    let takeover = Takeover::from_leases(
        &oss_node::meta_registers::MetaRegisters::default(),
        store,
        "",
        "node-2",
        1,
        1 << 20,
    );
    let two = node(&c, "node-2", 1, false, Some(takeover));
    if let Some(pool) = pool {
        two.role.set_standby_budget(pool);
    }
    (c, one, two, info)
}

fn found(node: &Node, info: &IndexInfo, id: &str) -> bool {
    node.role.get(info, 0, id, true).expect("reads").is_some()
}

/// node-1 hands the head it holds at `term` to node-2.
fn hand(c: &Cluster, term: i64) -> ShardHead {
    heads(c)
        .transfer("a", 0, ("node-1", "e1"), term, "ua", ("node-2", "e2"))
        .expect("transfers")
        .expect("handed")
}

#[test]
fn a_handed_over_shard_opens_from_its_standby_with_no_swap_and_fetches_only_the_delta() {
    let pool = budget();
    let (c, one, two, info) = rig(Some(&pool));
    let (term, generation) = (head(&c).0.term, register(&c).1);
    two.role
        .prepare(("a", "ua"), 0, term, i64::try_from(generation).expect("g"))
        .expect("prepared");
    let held = pool.in_use(Pool::OpenIndexes);
    assert!(held > 0);
    // Acknowledged after the prepare, published by the holder before it hands over.
    assert!(matches!(
        write_in(&one.role, "a", "2"),
        ItemResult::Written { .. }
    ));
    one.role.refresh(&info, 0).expect("the delta publish");
    let handed = hand(&c, term);
    let (_, head_generation) = head(&c);

    let before = counts(&c);
    two.role.hold(&info, 0).expect("opens");
    assert_eq!(two.role.transfer_opens(), (1, 0), "from the standby");
    assert_eq!(head(&c), (handed, head_generation), "no swap");
    assert_eq!(spent(&c, &before, S3Op::Put), 0);
    assert_eq!(spent(&c, &before, S3Op::List), 0);
    let reads = spent(&c, &before, S3Op::Get) + spent(&c, &before, S3Op::GetRange);
    // The descriptor, the head and the register, and the delta's one blob:
    // no more than a cold open of the same commit (measured at 5 below).
    assert!(reads <= 5, "{reads}");
    assert_eq!(pool.in_use(Pool::OpenIndexes), 0, "the standby is spent");
    assert!(found(&two, &info, "1") && found(&two, &info, "2"));

    // Its first publish swaps over the adopted generation, at its own term.
    assert!(matches!(
        write_in(&two.role, "a", "3"),
        ItemResult::Written { .. }
    ));
    two.role.refresh(&info, 0).expect("publishes");
    assert_eq!(register(&c).0, u64::try_from(term + 1).expect("t"));
}

#[test]
fn the_first_publish_after_a_hand_over_fails_when_the_register_moved_rather_than_overwrite_it() {
    let pool = budget();
    let (c, one, two, info) = rig(Some(&pool));
    let (term, generation) = (head(&c).0.term, register(&c).1);
    two.role
        .prepare(("a", "ua"), 0, term, i64::try_from(generation).expect("g"))
        .expect("prepared");
    hand(&c, term);
    two.role.hold(&info, 0).expect("opens");
    // A holder that publishes after its hand-over breaks the move's order.
    assert!(matches!(
        write_in(&one.role, "a", "late"),
        ItemResult::Written { .. }
    ));
    one.role
        .refresh(&info, 0)
        .expect("the holder's late publish");
    let moved = register(&c);
    assert!(matches!(
        write_in(&two.role, "a", "3"),
        ItemResult::Written { .. }
    ));
    assert!(two.role.refresh(&info, 0).is_err(), "the adoption is lost");
    assert_eq!(register(&c), moved, "the register is left as it was");
}

#[test]
fn a_handed_over_shard_with_no_standby_opens_from_the_whole_commit_with_no_swap() {
    let (c, _one, two, info) = rig(None);
    let term = head(&c).0.term;
    two.role.prepare(("a", "ua"), 0, term, 1).expect("prepared");
    let handed = hand(&c, term);
    let generation = head(&c).1;
    two.role.hold(&info, 0).expect("opens");
    assert_eq!(two.role.transfer_opens(), (0, 1));
    assert_eq!(head(&c), (handed, generation), "no swap, no new term");
    assert!(found(&two, &info, "1"));
}

#[test]
fn a_head_at_another_term_than_the_prepared_one_plus_one_is_taken_by_a_swap() {
    let pool = budget();
    let (c, _one, two, info) = rig(Some(&pool));
    let term = head(&c).0.term;
    two.role
        .prepare(("a", "ua"), 0, term + 5, 1)
        .expect("prepared");
    let handed = hand(&c, term);
    two.role.hold(&info, 0).expect("opens");
    assert_eq!(two.role.transfer_opens(), (0, 0), "not adopted");
    assert!(head(&c).0.term > handed.term, "taken by a swap");
    assert_eq!(pool.in_use(Pool::OpenIndexes), 0, "the prepare is spent");
    assert_eq!(two.role.prepared("ua", 0), None);
    assert!(found(&two, &info, "1"));
}

#[test]
fn a_handed_over_shard_whose_adoption_is_lost_is_let_go_and_reopened_by_a_swap() {
    let (c, one, two, info) = rig(None);
    let term = head(&c).0.term;
    two.role.prepare(("a", "ua"), 0, term, 1).expect("prepared");
    hand(&c, term);
    two.role.hold(&info, 0).expect("opens");
    assert!(matches!(
        write_in(&one.role, "a", "late"),
        ItemResult::Written { .. }
    ));
    one.role
        .refresh(&info, 0)
        .expect("the holder's late publish");
    assert!(matches!(
        write_in(&two.role, "a", "3"),
        ItemResult::Written { .. }
    ));
    assert!(two.role.refresh(&info, 0).is_err(), "the adoption is lost");
    assert!(!two.role.held("ua", 0), "let go");
    let moved = register(&c);
    let adopted_term = head(&c).0.term;
    // The swap names this node among the writers, so the take fences its
    // own log epoch: the write in that window answers a retriable 503, and
    // the next opens a new epoch.
    let first = write_in(&two.role, "a", "4");
    assert!(format!("{first:?}").contains("fenced"), "{first:?}");
    assert!(head(&c).0.term > adopted_term, "taken by a swap");
    let again = write_in(&two.role, "a", "4");
    assert!(matches!(again, ItemResult::Written { .. }), "{again:?}");
    two.role
        .refresh(&info, 0)
        .expect("publishes after the swap");
    assert!(register(&c).1 > moved.1);
    // The holder's late commit is kept, not overwritten. A write the new
    // owner acknowledged while both wrote is not promised: the two took the
    // same sequence numbers, which only a holder publishing after its
    // hand-over makes possible.
    for id in ["1", "late", "4"] {
        assert!(found(&two, &info, id), "{id}");
    }
}

#[test]
fn an_open_of_a_handed_over_shard_that_fails_is_retried_with_no_swap() {
    let pool = budget();
    let (c, one, two, info) = rig(Some(&pool));
    let (term, generation) = (head(&c).0.term, register(&c).1);
    two.role
        .prepare(("a", "ua"), 0, term, i64::try_from(generation).expect("g"))
        .expect("prepared");
    assert!(matches!(
        write_in(&one.role, "a", "2"),
        ItemResult::Written { .. }
    ));
    one.role.refresh(&info, 0).expect("the delta publish");
    let handed = hand(&c, term);
    let (_, head_generation) = head(&c);
    c.store.fail_next(S3Op::GetRange, 64);
    assert!(two.role.hold(&info, 0).is_err(), "the delta fetch fails");
    assert!(!two.role.held("ua", 0));
    c.store.fail_next(S3Op::GetRange, 0);
    let before = counts(&c);
    two.role.hold(&info, 0).expect("opens");
    let reads = spent(&c, &before, S3Op::Get) + spent(&c, &before, S3Op::GetRange);
    assert_eq!(
        reads, 5,
        "the descriptor, head and register, and both blobs"
    );
    assert_eq!(two.role.transfer_opens(), (1, 1), "warm, then cold");
    assert_eq!(head(&c), (handed, head_generation), "no swap");
    assert!(found(&two, &info, "1") && found(&two, &info, "2"));
}

#[test]
fn a_handed_over_shard_whose_standby_expired_opens_from_the_whole_commit_with_no_swap() {
    let pool = budget();
    let (c, _one, two, info) = rig(Some(&pool));
    two.role.set_standby_millis(0);
    let (term, generation) = (head(&c).0.term, register(&c).1);
    two.role
        .prepare(("a", "ua"), 0, term, i64::try_from(generation).expect("g"))
        .expect("prepared");
    two.role.drop_expired_prepares();
    assert_eq!(pool.in_use(Pool::OpenIndexes), 0, "the standby is gone");
    assert!(two.role.prepared("ua", 0).is_some(), "the prepare is not");
    let handed = hand(&c, term);
    let generation = head(&c).1;
    two.role.hold(&info, 0).expect("opens");
    assert_eq!(two.role.transfer_opens(), (0, 1));
    assert_eq!(head(&c), (handed, generation), "no swap");
    assert!(found(&two, &info, "1"));
}

#[test]
fn a_head_naming_writers_or_another_incarnation_is_taken_as_before() {
    for (writers, uuid) in [
        (vec!["node-1".to_owned()], "ua"),
        (Vec::new(), "an-older-ua"),
    ] {
        let pool = budget();
        let (c, _one, two, info) = rig(Some(&pool));
        let (current, _) = head(&c);
        two.role
            .prepare(("a", "ua"), 0, current.term, 1)
            .expect("prepared");
        plant(
            &c,
            &ShardHead {
                term: current.term + 1,
                owner_node_id: Some("node-2".into()),
                owner_ephemeral_id: Some("e2".into()),
                index_uuid: Some(uuid.into()),
                writers: writers.clone(),
                ..current.clone()
            },
        );
        let _ = two.role.hold(&info, 0);
        assert_eq!(two.role.transfer_opens(), (0, 0), "{writers:?} {uuid}");
        assert!(head(&c).0.term > current.term + 1, "taken by a swap");
    }
}

#[test]
fn a_prepared_shard_not_yet_handed_over_is_refused_and_keeps_its_standby() {
    let pool = budget();
    let (c, _one, two, info) = rig(Some(&pool));
    let term = head(&c).0.term;
    two.role.prepare(("a", "ua"), 0, term, 1).expect("prepared");
    let err = two.role.hold(&info, 0).expect_err("held by node-1");
    assert_eq!(err.holder.as_deref(), Some("node-1"));
    assert!(two.role.standby_of("ua", 0).is_some());
    assert_eq!(two.role.transfer_opens(), (0, 0));
}

/// Records what the role tells readers of its commits.
#[derive(Default)]
struct Told(std::sync::Mutex<Vec<(String, bool)>>);

impl oss_node::writer::CommitSink for Told {
    fn published(&self, _: &str, uuid: &str, _: u32, _: &[u8], taken_over: bool) {
        self.0
            .lock()
            .expect("told")
            .push((uuid.to_owned(), taken_over));
    }
}

#[test]
fn a_handed_over_shard_tells_its_readers_it_was_taken_over_and_owes_no_publish() {
    let pool = budget();
    let (c, _one, two, info) = rig(Some(&pool));
    let told = Arc::new(Told::default());
    assert!(two.role.set_commit_sink(Arc::clone(&told) as _));
    let (term, generation) = (head(&c).0.term, register(&c).1);
    two.role
        .prepare(("a", "ua"), 0, term, i64::try_from(generation).expect("g"))
        .expect("prepared");
    hand(&c, term);
    two.role.hold(&info, 0).expect("opens");
    assert_eq!(two.role.transfer_opens(), (1, 0));
    // Readers hold the old holder's tail: the adopted commit is announced as
    // a take, so they drop it and follow this node's.
    assert_eq!(
        told.0.lock().expect("told").as_slice(),
        &[("ua".to_owned(), true)]
    );
    assert!(two.role.newest_commit("ua", 0).is_some());
    // Everything the shard holds is in that commit: the publish timer's
    // pass owes it nothing.
    let before = counts(&c);
    let _ = two.role.publish_due();
    assert_eq!(spent(&c, &before, S3Op::Put), 0, "nothing owed");
}

/// Records what the count watch reports to the owner of the index.
#[derive(Default)]
struct Reports(std::sync::Mutex<Vec<oss_transport::actions::threshold::ThresholdRequest>>);

impl oss_node::ism_watch::Reporter for Reports {
    fn report(&self, request: oss_transport::actions::threshold::ThresholdRequest) {
        self.0.lock().expect("reports").push(request);
    }
}

#[test]
fn an_opened_shard_asks_the_owner_of_its_index_and_a_staged_commit_reports_at_the_threshold() {
    let pool = budget();
    let (c, _one, two, info) = rig(Some(&pool));
    let reports = Arc::new(Reports::default());
    let watch = Arc::new(oss_node::ism_watch::CountWatch::new(
        Arc::clone(&reports) as _,
        || 0,
    ));
    assert!(two.role.set_count_watch(Arc::clone(&watch)));
    let (term, generation) = (head(&c).0.term, register(&c).1);
    two.role
        .prepare(("a", "ua"), 0, term, i64::try_from(generation).expect("g"))
        .expect("prepared");
    hand(&c, term);
    two.role.hold(&info, 0).expect("opens");
    // The hello names the shard and carries its documents.
    let hello = reports.0.lock().expect("reports").clone();
    assert_eq!(hello.len(), 1, "{hello:?}");
    assert_eq!((hello[0].uuid.as_str(), hello[0].shard), ("ua", 0));
    // The owner's answer starts a watch; the commit the role stages next
    // reports once its count reaches it.
    watch.answered(
        &hello[0],
        oss_transport::actions::threshold::ThresholdResponse {
            settled: false,
            next: 0,
        },
    );
    let manifest = two.role.newest_commit("ua", 0).expect("a commit");
    assert!(two.role.staged("ua", 0, &manifest));
    assert!(
        reports.0.lock().expect("reports").len() >= 2,
        "the staged commit reported"
    );
}
