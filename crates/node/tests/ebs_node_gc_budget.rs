//! docs/specs/ebs-node-gc AC-12: what a holder's GC pass costs in
//! object-store requests, over the real stripes, descriptors and record on
//! the in-process S3 emulator; the held copies are a fake, since they are
//! on the node's disk.

#![cfg(all(feature = "reader", feature = "writer"))]
// ARITH: test sizes and counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::BTreeMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::state::BlobState;
use oss_blob::{BlobStore, Emulator};
use oss_cluster::holdings::Holdings;
use oss_format::IndexRecord;
use oss_meta::{ChangeKind, ChangeStripes, DeleteMode, DescriptorStore};
use oss_node::ebs_drain::DrainCommits;
use oss_node::node_gc::{self, Held, HeldShard, Record, Watch};
use oss_testkit::budget;

const STEP: Duration = Duration::from_secs(300);

/// Held copies in memory: what a pass holds and lets go.
#[derive(Default)]
struct Copies(Mutex<Vec<HeldShard>>);

impl Held for Copies {
    fn held_shards(&self) -> Vec<HeldShard> {
        self.0.lock().unwrap().clone()
    }

    fn release_untouched_since(&self, shard: &str, _: Instant) -> bool {
        self.0.lock().unwrap().retain(|(s, _)| s != shard);
        true
    }

    fn holds(&self, shard: &str) -> bool {
        self.0.lock().unwrap().iter().any(|(s, _)| s == shard)
    }
}

fn descriptors(s3: &Arc<Emulator>) -> DescriptorStore {
    DescriptorStore::new(
        Arc::clone(s3) as Arc<dyn BlobStore>,
        "",
        DeleteMode::Tombstone,
    )
    .expect("descriptors")
}

fn stripes(s3: &Arc<Emulator>) -> ChangeStripes {
    ChangeStripes::new(Arc::clone(s3) as Arc<dyn BlobStore>, "").expect("stripes")
}

/// Two names in two stripes.
fn names() -> (String, String) {
    let first = "logs".to_owned();
    let second = (0..)
        .map(|i| format!("metrics{i}"))
        .find(|n| ChangeStripes::stripe_of(n) != ChangeStripes::stripe_of(&first))
        .unwrap();
    (first, second)
}

struct Rig {
    s3: Arc<Emulator>,
    copies: Arc<Copies>,
    watch: Watch,
}

/// A holder of both shards of two indexes, its record naming them, its
/// marks taken.
fn rig(hold: bool) -> Rig {
    let s3 = Arc::new(Emulator::new(64 << 20, 7));
    let (first, second) = names();
    let copies = Arc::new(Copies::default());
    let state = Arc::new(BlobState::new(Arc::clone(&s3) as Arc<dyn BlobStore>));
    let holdings = Arc::new(Holdings::claim(state, "", "node-1", "e1").expect("claimed"));
    for (name, uuid) in [(&first, "u1"), (&second, "u2")] {
        descriptors(&s3)
            .create(&IndexRecord::new(name, uuid, 2), 1, &mut vec![0u8; 1 << 16])
            .expect("created");
        if hold {
            for shard in 0..2 {
                let shard = format!("{uuid}/{shard}");
                holdings.add(&format!("{shard} {name}")).expect("added");
                copies
                    .0
                    .lock()
                    .unwrap()
                    .push((shard, Some(Arc::from(name.as_str()))));
            }
        }
    }
    let watch = Watch::new(
        Box::new(stripes(&s3)),
        Box::new(DrainCommits::new(
            descriptors(&s3),
            Arc::clone(&s3) as Arc<dyn BlobStore>,
            "",
        )),
        Arc::clone(&copies) as Arc<dyn Held>,
        holdings as Arc<dyn Record>,
    );
    // Each stripe changed once before the marks: the usual case, a stripe
    // blob to read.
    let s = stripes(&s3);
    for name in [&first, &second] {
        s.bump(name, ChangeKind::Changed).expect("bumped");
    }
    watch.mark();
    Rig { s3, copies, watch }
}

impl Rig {
    /// The requests `what` makes.
    fn counted(&self, what: impl FnOnce()) -> u64 {
        let before = self.s3.meter().total();
        what();
        self.s3.meter().total() - before
    }

    fn pass(&self) {
        self.watch.pass(Instant::now(), STEP);
    }
}

// docs/specs/ebs-node-gc AC-3 and AC-12
#[test]
fn an_idle_pass_reads_the_stripes_of_the_held_names_and_nothing_else() {
    let r = rig(true);
    let measured = r.counted(|| r.pass());
    let stats = r.watch.stats();
    let reads = stats.stripe_reads.load(Relaxed);
    assert_eq!(
        (reads, stats.lookups.load(Relaxed)),
        (4, 0),
        "two at the marks, two now"
    );
    budget::check(
        "ebs.node_gc.idle_pass.requests",
        measured,
        "two held indexes in two stripes, nothing changed",
    );
}

// docs/specs/ebs-node-gc AC-1 and AC-12
#[test]
fn a_delete_pass_reads_the_stripes_one_descriptor_and_writes_each_chunk_touched() {
    let r = rig(true);
    let (first, _) = names();
    let s = stripes(&r.s3);
    s.bump(&first, ChangeKind::PendingDelete).expect("pending");
    descriptors(&r.s3).delete(&first).expect("deleted");
    s.bump(&first, ChangeKind::Deleted).expect("applied");
    let chunks: std::collections::BTreeSet<usize> = ["u1/0", "u1/1"]
        .into_iter()
        .map(oss_cluster::holdings::chunk_of)
        .collect();
    assert_eq!(chunks.len(), 2, "the two lines in two record chunks");
    let measured = r.counted(|| r.pass());
    assert_eq!(r.copies.0.lock().unwrap().len(), 2, "the other index's");
    let stats = r.watch.stats();
    // The breakdown of the count: two stripe reads now (two at the marks),
    // one index looked up, two record lines removed in two chunks.
    assert_eq!(
        (
            stats.stripe_reads.load(Relaxed),
            stats.lookups.load(Relaxed),
            stats.released.load(Relaxed),
            stats.lines_removed.load(Relaxed),
            stats.dropped.load(Relaxed),
        ),
        (4, 1, 2, 2, 0)
    );
    budget::check(
        "ebs.node_gc.delete_pass.requests",
        measured,
        "one of two held indexes deleted: its two shards let go",
    );
}

// docs/specs/ebs-node-gc AC-3, AC-11 and AC-12
#[test]
fn a_node_holding_nothing_and_a_gc_turned_off_ask_for_nothing() {
    let r = rig(false);
    let measured = r.counted(|| {
        r.pass();
        r.pass();
    });
    budget::check(
        "ebs.node_gc.nothing_held.requests",
        measured,
        "two passes, no shard held",
    );
    let r = rig(true);
    let off: BTreeMap<String, String> = [(
        "serverless.copies.gc.interval_millis".to_owned(),
        "0".to_owned(),
    )]
    .into();
    let start = Instant::now();
    let measured = r.counted(|| {
        for hour in 0..24 {
            r.watch.tick(
                node_gc::interval(&off),
                start + Duration::from_secs(3_600 * hour),
            );
        }
    });
    assert_eq!(r.watch.stats().passes.load(Relaxed), 0);
    budget::check(
        "ebs.node_gc.off.requests",
        measured,
        "a day of ticks with the interval 0",
    );
}
