//! docs/specs/tail-keep-pressure: a shard whose kept tail nears its bound
//! has its register written at the next publish pass, before the keep
//! drops records.

// ARITH: test arithmetic on counts and durations; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, S3Op};
use oss_cluster::copies::CopyRule;
use oss_cluster::placement::ROLE_SEARCH;
use oss_format::{NodeLease, ShardRef, WalRecord};
use oss_node::copy_gate::{
    BACKOFF_FIRST, COOLDOWN, ConfirmLink, CopyGates, GateConfig, LinkError, Mode,
};
use oss_node::push_link::Leases;
use oss_node::tail_keep::{Limits, Pressed, TailKeep};
use oss_node::writer::TailSink;
use oss_transport::actions::copy_confirm::{CopyConfirmRequest, CopyConfirmResponse};

use oss_writer::publish::lazy::Policy;

use super::writer_takeover::{
    Clock, Cluster, Node, cluster, create, node_lazy, seq, write, write_source,
};

const LONG: Duration = Duration::from_secs(3_600);
/// Three quarters of it is six.
const RECORDS: usize = 8;

/// A tail that keeps records in a [`TailKeep`] and counts what the pass
/// did for pressed shards.
struct Kept {
    keep: TailKeep,
    flushes: AtomicU64,
    publishes: AtomicU64,
}

impl Kept {
    fn new(limits: Limits) -> Arc<Self> {
        Arc::new(Self {
            keep: TailKeep::with_limits(limits),
            flushes: AtomicU64::new(0),
            publishes: AtomicU64::new(0),
        })
    }

    fn records(&self) -> u64 {
        self.keep.stats().records
    }

    fn relieved(&self) -> (u64, u64) {
        (
            self.flushes.load(Ordering::SeqCst),
            self.publishes.load(Ordering::SeqCst),
        )
    }
}

impl TailSink for Kept {
    fn acked(&self, _: &str, uuid: &str, shard: u32, records: &[WalRecord<'static>]) {
        self.keep.acked(uuid, shard, records, true);
    }

    fn published(&self, uuid: &str, shard: u32, checkpoint: i64) {
        self.keep.published(uuid, shard, checkpoint);
    }

    fn released(&self, uuid: &str, shard: u32) {
        self.keep.released(uuid, shard);
    }

    fn pressed(&self) -> Vec<Pressed> {
        self.keep.pressed()
    }

    fn holds_through(&self, uuid: &str, shard: u32, through: i64) -> bool {
        self.keep.holds_through(uuid, shard, through)
    }

    fn relieved(&self, flushed: bool) {
        let counter = if flushed {
            &self.flushes
        } else {
            &self.publishes
        };
        counter.fetch_add(1, Ordering::SeqCst);
    }
}

fn generation(c: &Cluster) -> u64 {
    let at = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    };
    let mut buf = vec![0u8; 1 << 16];
    c.store
        .read_register(&at.manifest_key("").expect("key"), &mut buf)
        .expect("reads")
        .expect("registered")
        .generation
}

fn requests(c: &Cluster) -> u64 {
    c.store.meter().total()
}

fn puts(c: &Cluster) -> u64 {
    c.store.meter().count(S3Op::Put)
}

/// node-1 staging commits, a write due a second after it was taken, on a
/// clock that moves only when [`stage`] moves it.
fn node(c: &Cluster) -> (Node, Arc<AtomicU64>) {
    create(c, "logs", "u1");
    let now = Arc::new(AtomicU64::new(1_000));
    let read = Arc::clone(&now);
    let clock: Clock = Box::new(move || read.load(Ordering::SeqCst));
    let one = node_lazy(
        c,
        "node-1",
        1,
        false,
        None,
        Some(LONG),
        (false, false, None),
        (None, None),
        (Policy::new(1_000, 0, 250), clock),
    );
    (one, now)
}

/// A pass after the lazy age: what was written is staged.
fn stage(one: &Node, now: &AtomicU64) {
    now.fetch_add(2_000, Ordering::SeqCst);
    let pass = one.role.publish_due();
    assert!(pass.failed.is_empty(), "{:?}", pass.failed);
    assert_eq!(pass.published, 1, "staged");
}

/// node-1 as [`node`] with a tail of `limits` and the pressure switch at
/// `pressure`: `a` written to the register.
fn staging(c: &Cluster, limits: Limits, pressure: bool) -> (Node, Arc<Kept>, Arc<AtomicU64>) {
    let (one, now) = node(c);
    let kept = Kept::new(limits);
    assert!(
        one.role
            .set_tail_sink(Arc::clone(&kept) as Arc<dyn TailSink>)
    );
    one.role
        .checkpoint_age()
        .expect("staging")
        .set_pressure_flush(pressure);
    assert_eq!(seq(&write(&one.role, "a")), 0);
    assert_eq!(one.role.publish_due().published, 1, "the fence writes");
    assert_eq!(kept.records(), 0, "a register write lets the keep go");
    (one, kept, now)
}

fn records(records: usize) -> Limits {
    Limits {
        shard_records: records,
        ..Limits::default()
    }
}

/// Writes `n` documents after `from`, one bulk each.
fn write_n(one: &Node, from: usize, n: usize) {
    for i in from..from.saturating_add(n) {
        let _ = seq(&write(&one.role, &format!("d{i}")));
    }
}

fn set_pressure(one: &Node, on: bool) {
    one.role
        .checkpoint_age()
        .expect("staging")
        .set_pressure_flush(on);
}

// docs/specs/tail-keep-pressure AC-2, AC-5
#[test]
fn a_shard_pressed_by_records_has_its_staged_commit_written_by_the_next_pass_with_no_upload() {
    let c = cluster();
    let (one, kept, now) = staging(&c, records(RECORDS), false);
    let registered = generation(&c);
    write_n(&one, 1, 7);
    stage(&one, &now);
    assert_eq!(generation(&c), registered, "the register did not move");
    // One more after the stage: the staged commit holds what must go, not
    // everything kept.
    write_n(&one, 8, 1);
    assert_eq!(kept.records(), 8, "eight of eight kept, past six");
    set_pressure(&one, true);
    let (before, put_before) = (requests(&c), puts(&c));
    let pass = one.role.publish_due();
    assert!(pass.failed.is_empty(), "{:?}", pass.failed);
    assert_eq!(pass.published, 0, "nothing due to stage");
    assert_eq!(
        (requests(&c) - before, puts(&c) - put_before),
        (1, 1),
        "one register write: no snapshot, no upload"
    );
    assert!(generation(&c) > registered, "written well before an hour");
    assert_eq!(kept.records(), 1, "the write after the stage stays kept");
    assert_eq!(kept.relieved(), (1, 0));
    let before = requests(&c);
    assert!(one.role.publish_due().failed.is_empty());
    assert_eq!(requests(&c) - before, 0, "an idle index makes no request");
    // Writing on past the bound: each pass stages and the pressure writes
    // the register, so the keep never drops.
    for round in 0..3 {
        write_n(&one, round * 7 + 9, 7);
        stage(&one, &now);
    }
    assert_eq!(kept.keep.stats().dropped, 0, "22 written to a keep of 8");
    assert_eq!(kept.relieved(), (4, 0));
}

// docs/specs/tail-keep-pressure AC-2, AC-5
#[test]
fn a_shard_under_three_quarters_is_not_written_early() {
    let c = cluster();
    let (one, kept, now) = staging(&c, records(RECORDS), true);
    let registered = generation(&c);
    write_n(&one, 1, 6);
    stage(&one, &now);
    let before = requests(&c);
    assert!(one.role.publish_due().failed.is_empty());
    assert_eq!(requests(&c) - before, 0, "six of eight: no request");
    assert_eq!(generation(&c), registered);
    assert_eq!(kept.records(), 6);
    assert_eq!(kept.relieved(), (0, 0));
}

// docs/specs/tail-keep-pressure AC-3
#[test]
fn a_pressed_shard_with_nothing_staged_is_published_in_full() {
    let c = cluster();
    let (one, kept, _now) = staging(&c, records(RECORDS), true);
    let registered = generation(&c);
    write_n(&one, 1, 7);
    let pass = one.role.publish_due();
    assert!(pass.failed.is_empty(), "{:?}", pass.failed);
    assert!(generation(&c) > registered, "a full publish wrote it");
    assert_eq!(kept.records(), 0);
    assert_eq!(kept.relieved(), (0, 1));
    assert_eq!(kept.keep.stats().dropped, 0);
}

// docs/specs/tail-keep-pressure AC-3
#[test]
fn large_records_past_what_the_staged_commit_holds_are_published_in_full() {
    let c = cluster();
    // Three quarters of 4,000 bytes is 3,000: a small record, then three of
    // about 1,100 bytes.
    let limits = Limits {
        shard_bytes: 4_000,
        ..Limits::default()
    };
    let (one, kept, now) = staging(&c, limits, false);
    let _ = seq(&write(&one.role, "b1"));
    stage(&one, &now);
    let registered = generation(&c);
    // Later writes are not staged (the clock stays): the staged commit holds
    // b1 alone, and letting it go leaves the keep over 3,000 bytes.
    let big = format!(r#"{{"n":1,"s":"{}"}}"#, "x".repeat(1_080));
    for id in ["b2", "b3", "b4"] {
        let _ = seq(&write_source(&one.role, "logs", id, &big));
    }
    assert_eq!(kept.records(), 4);
    assert!(kept.keep.stats().bytes > 3_000 + 20);
    set_pressure(&one, true);
    let pass = one.role.publish_due();
    assert!(pass.failed.is_empty(), "{:?}", pass.failed);
    assert!(generation(&c) > registered);
    assert_eq!(kept.records(), 0, "a full publish holds all four");
    assert_eq!(kept.relieved(), (0, 1));
    assert_eq!(kept.keep.stats().dropped, 0);
}

// docs/specs/tail-keep-pressure AC-6
#[test]
fn with_the_switch_off_a_pressed_shard_waits_for_its_age_and_turning_it_off_stops_the_next_pass() {
    let c = cluster();
    let (one, kept, now) = staging(&c, records(RECORDS), true);
    write_n(&one, 1, 7);
    stage(&one, &now);
    assert_eq!(kept.relieved(), (1, 0), "on: written by the staging pass");
    set_pressure(&one, false);
    let registered = generation(&c);
    write_n(&one, 8, 7);
    stage(&one, &now);
    assert_eq!(generation(&c), registered, "off: staged, not written");
    let before = requests(&c);
    assert!(one.role.publish_due().failed.is_empty());
    assert_eq!(requests(&c) - before, 0, "off: nothing early");
    write_n(&one, 15, 3);
    stage(&one, &now);
    assert_eq!(
        kept.keep.stats().dropped,
        2,
        "as before: ten of eight drop two"
    );
    assert_eq!(kept.relieved(), (1, 0));
}

// docs/specs/tail-keep-pressure AC-2
#[test]
fn a_node_pressed_by_bytes_has_its_shards_staged_commit_written() {
    let c = cluster();
    // Records of about ten bytes; three quarters of the node's 80 is 60.
    let limits = Limits {
        node_bytes: 80,
        ..Limits::default()
    };
    let (one, kept, now) = staging(&c, limits, true);
    let registered = generation(&c);
    write_n(&one, 1, 4);
    stage(&one, &now);
    assert_eq!(generation(&c), registered, "under: staged only");
    write_n(&one, 5, 3);
    assert!(kept.keep.stats().bytes > 60);
    stage(&one, &now);
    assert!(generation(&c) > registered);
    assert_eq!(kept.records(), 0);
    assert_eq!(kept.relieved(), (1, 0));
    assert_eq!(kept.keep.stats().dropped, 0);
}

/// The holders' fleet: node-1 in zone a, b1 in zone b.
struct Fleet(Arc<[NodeLease]>);

impl Leases for Fleet {
    fn current(&self) -> Arc<[NodeLease]> {
        Arc::clone(&self.0)
    }
}

const NOW: i64 = 1_000_000;

fn lease(node: &str, zone: &str) -> NodeLease {
    let mut lease = NodeLease::new(node, "e", "127.0.0.1:9300", NOW + 60_000);
    lease.set_zone(Some(zone.to_owned()));
    lease.set_roles([ROLE_SEARCH.to_owned()]);
    lease
}

/// Confirms while `up`, gets no answer otherwise; counts every call.
struct Holder {
    up: AtomicBool,
    calls: AtomicU64,
}

impl ConfirmLink for Holder {
    fn confirm(
        &self,
        holder: &NodeLease,
        _: &CopyConfirmRequest,
        _: Instant,
    ) -> Result<CopyConfirmResponse, LinkError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.up.load(Ordering::SeqCst) {
            Ok(CopyConfirmResponse::Confirmed {
                ephemeral_id: holder.ephemeral_id.clone(),
            })
        } else {
            Err(LinkError::Lost)
        }
    }
}

// docs/specs/tail-keep-pressure AC-4
#[test]
fn under_enforce_with_copies_short_a_pressed_flush_stays_staged_and_waits_out_the_backoff() {
    let c = cluster();
    let (one, now) = node(&c);
    let kept = Kept::new(records(RECORDS));
    assert!(
        one.role
            .set_tail_sink(Arc::clone(&kept) as Arc<dyn TailSink>)
    );
    let holder = Arc::new(Holder {
        up: AtomicBool::new(true),
        calls: AtomicU64::new(0),
    });
    let gates = CopyGates::with_clock(
        "node-1",
        "",
        Arc::new(Fleet(vec![lease("node-1", "a"), lease("b1", "b")].into())),
        Arc::clone(&holder) as Arc<dyn ConfirmLink>,
        GateConfig {
            mode: Mode::Enforce,
            rule: CopyRule::new(2, 2).expect("rule"),
            deadline: Duration::from_millis(200),
            rate: 0,
            spare: 0,
        },
        Box::new(|| NOW),
    );
    assert!(one.role.set_copy_gates(gates));
    assert_eq!(seq(&write(&one.role, "a")), 0);
    assert_eq!(one.role.publish_due().published, 1, "the fence writes");
    let registered = generation(&c);
    write_n(&one, 1, 7);
    stage(&one, &now);
    holder.up.store(false, Ordering::SeqCst);
    set_pressure(&one, true);
    let calls = holder.calls.load(Ordering::SeqCst);
    let pass = one.role.publish_due();
    assert_eq!(pass.failed.len(), 1, "short: {:?}", pass.failed);
    assert!(
        holder.calls.load(Ordering::SeqCst) > calls,
        "a round was made"
    );
    assert_eq!(generation(&c), registered, "the commit stays staged");
    assert_eq!(kept.records(), 7);
    // Inside the backoff (1 s): no round, no store request.
    let (calls, before) = (holder.calls.load(Ordering::SeqCst), requests(&c));
    let pass = one.role.publish_due();
    assert_eq!(pass.failed.len(), 1, "{:?}", pass.failed);
    assert_eq!(holder.calls.load(Ordering::SeqCst), calls, "no round");
    assert_eq!(requests(&c) - before, 0, "no request");
    assert_eq!(kept.relieved(), (0, 0), "nothing written");
    // Past it and the failed holder's cooldown, with the holder back, the
    // staged commit is written.
    holder.up.store(true, Ordering::SeqCst);
    std::thread::sleep(COOLDOWN.max(BACKOFF_FIRST) + Duration::from_millis(200));
    let before = puts(&c);
    let pass = one.role.publish_due();
    assert!(pass.failed.is_empty(), "{:?}", pass.failed);
    assert_eq!(puts(&c) - before, 1, "the staged commit, no upload");
    assert!(generation(&c) > registered);
    assert_eq!(kept.records(), 0);
    assert_eq!(kept.relieved(), (1, 0));
    assert_eq!(kept.keep.stats().dropped, 0);
    // A pressed shard with nothing staged (no lazy publish due): its full
    // publish comes up short, and inside the backoff that follows it is
    // refused before any publish, with no round and no request.
    write_n(&one, 8, 7);
    holder.up.store(false, Ordering::SeqCst);
    let calls = holder.calls.load(Ordering::SeqCst);
    let pass = one.role.publish_due();
    assert_eq!(pass.failed.len(), 1, "short: {:?}", pass.failed);
    assert!(
        holder.calls.load(Ordering::SeqCst) > calls,
        "a round was made"
    );
    let (calls, before) = (holder.calls.load(Ordering::SeqCst), requests(&c));
    let pass = one.role.publish_due();
    assert_eq!(pass.failed.len(), 1, "{:?}", pass.failed);
    assert_eq!(holder.calls.load(Ordering::SeqCst), calls, "no round");
    assert_eq!(requests(&c) - before, 0, "no request");
    assert_eq!(kept.relieved(), (1, 0));
}
