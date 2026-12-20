//! The replica's upkeep thread (docs/specs/ebs-quorum-upkeep AC-3, node
//! side): who is read, how often, and that nothing is dropped without a
//! register.

use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;

use oss_quorum_log::{Append, FsDisk, QuorumReplica};
use oss_testkit::TempDir;

use super::super::State;
use super::*;

/// A register's floor and listed epochs, or none.
type Listed = Option<(u64, Vec<u64>)>;

/// Registers answered from a map; each read counted.
#[derive(Default)]
struct Fake {
    values: Mutex<HashMap<String, Listed>>,
    reads: Arc<AtomicUsize>,
}

impl Fake {
    fn set(&self, writer: &str, value: Listed) {
        self.values.lock().unwrap().insert(writer.to_owned(), value);
    }
}

impl Registers for Arc<Fake> {
    fn listed(&self, writer: &str) -> Option<(u64, Vec<u64>)> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.values.lock().unwrap().get(writer).cloned().flatten()
    }
}

struct Rig {
    _dir: TempDir,
    replica: Arc<QuorumReplica>,
    fake: Arc<Fake>,
    upkeep: Upkeep,
    own: Arc<AtomicUsize>,
}

fn rig() -> Rig {
    let dir = TempDir::new("quorum-upkeep");
    let replica =
        Arc::new(QuorumReplica::open(Box::new(FsDisk::new(dir.path()).unwrap())).unwrap());
    let slot = ReplicaSlot::opening();
    assert!(slot.opened(State::Open(Arc::clone(&replica))));
    let fake = Arc::new(Fake::default());
    let own = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&own);
    let upkeep = Upkeep::new(
        slot,
        Box::new(Arc::clone(&fake)),
        Some(Box::new(move || {
            counted.fetch_add(1, Ordering::Relaxed);
            0
        })),
    );
    Rig {
        _dir: dir,
        replica,
        fake,
        upkeep,
        own,
    }
}

fn append(r: &QuorumReplica, writer: &str, epoch: u64) {
    r.append(&Append {
        writer,
        epoch,
        incarnation: r.incarnation(),
        start: 0,
        ordinal: 0,
        lac: None,
        trim: 0,
        bytes: b"frame",
    })
    .unwrap();
}

fn held(r: &QuorumReplica, writer: &str) -> Vec<u64> {
    r.held_epochs()
        .into_iter()
        .find(|h| &*h.writer == writer)
        .map_or_else(Vec::new, |h| h.epochs)
}

fn reads(r: &Rig) -> usize {
    r.fake.reads.load(Ordering::Relaxed)
}

#[test]
fn a_writer_holding_only_its_live_epoch_is_never_read() {
    let r = rig();
    append(&r.replica, "w", 1);
    let t = Instant::now();
    for k in 0..5u32 {
        r.upkeep.tick(t + MAX_WAIT * k);
    }
    assert_eq!(reads(&r), 0);
    assert_eq!(
        r.own.load(Ordering::Relaxed),
        5,
        "the own upkeep runs each tick"
    );
}

#[test]
fn a_stale_epoch_is_dropped_once_the_register_no_longer_lists_it() {
    let r = rig();
    append(&r.replica, "w", 1);
    append(&r.replica, "w", 2);
    r.fake.set("w", Some((2, vec![2])));
    r.upkeep.tick(Instant::now());
    assert_eq!(reads(&r), 1);
    assert_eq!(held(&r.replica, "w"), vec![2]);
    assert_eq!(r.upkeep.counts(), (1, 1));
}

#[test]
fn reads_back_off_to_an_hour_while_nothing_drops_and_a_new_epoch_resets_them() {
    let r = rig();
    append(&r.replica, "w", 1);
    append(&r.replica, "w", 2);
    // The register still lists both: nothing to drop.
    r.fake.set("w", Some((2, vec![1, 2])));
    let t = Instant::now();
    r.upkeep.tick(t);
    r.upkeep.tick(t + FIRST_WAIT);
    assert_eq!(reads(&r), 1, "the wait doubled to two minutes");
    r.upkeep.tick(t + FIRST_WAIT * 2);
    assert_eq!(reads(&r), 2);
    // Each read doubles the wait up to the hour; reading every ten seconds
    // for a day stays within one read a minute and settles at one an hour.
    let mut at = t + FIRST_WAIT * 2;
    let day = t + Duration::from_secs(86_400);
    while at < day {
        at += TICK;
        r.upkeep.tick(at);
    }
    let made = reads(&r);
    assert!((20..=30).contains(&made), "{made} reads in a day");
    // A new epoch held is read at once.
    append(&r.replica, "w", 3);
    r.fake.set("w", Some((3, vec![3])));
    r.upkeep.tick(at + TICK);
    assert_eq!(reads(&r), made + 1);
    assert_eq!(held(&r.replica, "w"), vec![3]);
}

#[test]
fn an_unreadable_register_drops_nothing_and_backs_off() {
    let r = rig();
    append(&r.replica, "w", 1);
    append(&r.replica, "w", 2);
    r.fake.set("w", None);
    let t = Instant::now();
    r.upkeep.tick(t);
    r.upkeep.tick(t + FIRST_WAIT);
    assert_eq!(reads(&r), 1);
    assert_eq!(held(&r.replica, "w"), vec![1, 2]);
}

#[test]
fn only_stale_writers_are_read_each_on_its_own_schedule() {
    let r = rig();
    append(&r.replica, "live", 4);
    append(&r.replica, "w", 1);
    append(&r.replica, "w", 2);
    r.replica.seal("closed", 1).unwrap();
    append(&r.replica, "sealed", 1);
    r.replica.seal("sealed", 1).unwrap();
    r.fake.set("w", Some((2, vec![2])));
    r.fake.set("sealed", Some((3, vec![3])));
    r.upkeep.tick(Instant::now());
    assert_eq!(
        reads(&r),
        2,
        "w and sealed; never live or a seal-only writer"
    );
    assert_eq!(held(&r.replica, "sealed"), Vec::<u64>::new());
    assert_eq!(held(&r.replica, "w"), vec![2]);
    assert_eq!(held(&r.replica, "live"), vec![4]);
}

#[test]
fn the_store_registers_read_a_register_and_an_absent_one_is_none() {
    let state: Arc<dyn StateStore> = Arc::new(oss_blob::MemState::new(1 << 20));
    let registers = StoreRegisters::new(Arc::clone(&state), "t/");
    assert_eq!(registers.listed("w"), None);
    let ensembles = Ensembles::new(state.as_ref(), "t/", "w").unwrap();
    let fragment = oss_format::EnsembleFragment {
        first: 0,
        replicas: vec![oss_format::EnsembleReplica {
            node_id: "w".into(),
            incarnation: [1; 16],
        }],
    };
    let read = ensembles.read().unwrap();
    let read = ensembles.open(&read, [1; 16], fragment.clone()).unwrap();
    ensembles.open(&read, [2; 16], fragment).unwrap();
    assert_eq!(registers.listed("w"), Some((2, vec![1, 2])));
}

#[test]
fn a_writer_left_holding_only_its_registers_floor_epoch_is_never_read_again() {
    let r = rig();
    append(&r.replica, "w", 1);
    append(&r.replica, "w", 2);
    r.replica.seal("w", 2).unwrap();
    // Collected: the register keeps only its highest epoch.
    r.fake.set("w", Some((2, vec![2])));
    let t = Instant::now();
    r.upkeep.tick(t);
    assert_eq!(held(&r.replica, "w"), vec![2]);
    let day = Duration::from_secs(86_400);
    for k in 1..=48u32 {
        r.upkeep.tick(t + day / 2 * k);
    }
    assert_eq!(reads(&r), 1, "a sealed floor epoch can never go");
    // The writer comes back here: read again.
    append(&r.replica, "w", 3);
    r.replica.seal("w", 3).unwrap();
    r.fake.set("w", Some((3, vec![3])));
    r.upkeep.tick(t + day * 25);
    assert_eq!(reads(&r), 2);
    assert_eq!(held(&r.replica, "w"), vec![3]);
}
