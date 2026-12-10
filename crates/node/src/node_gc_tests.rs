#![cfg(test)]
//! docs/specs/ebs-node-gc: the stripe watch over fakes of the stripes, the
//! look-ups, the held copies and the record.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_meta::{ChangeStripes, Snapshot};

use super::{Held, HeldShard, Lookups, MAX_LOOKUPS, Record, Stripes, Watch};
use crate::ebs_drain::Looks;

const STEP: Duration = Duration::from_secs(300);

/// The stripes: one snapshot each, changed by `bump`.
#[derive(Default)]
struct World {
    snaps: Mutex<HashMap<usize, Snapshot>>,
    failing: Mutex<HashSet<usize>>,
    reads: Mutex<Vec<usize>>,
}

fn empty() -> Snapshot {
    Snapshot {
        epoch: 1,
        generation: 0,
        oldest_kept: 1,
        changed: HashMap::new(),
        pending: HashSet::new(),
        read_started: Instant::now(),
    }
}

impl World {
    /// A change to `name`: pending (a delete about to apply) or applied.
    fn bump(&self, name: &str, pending: bool) {
        let mut snaps = self.snaps.lock().unwrap();
        let snap = snaps
            .entry(ChangeStripes::stripe_of(name))
            .or_insert_with(empty);
        snap.generation = snap.generation.saturating_add(1);
        snap.changed.insert(name.to_owned(), snap.generation);
        if pending {
            snap.pending.insert(name.to_owned());
        } else {
            snap.pending.remove(name);
            if snap.oldest_kept > snap.generation {
                snap.oldest_kept = snap.generation;
            }
        }
    }

    /// `name`'s stripe drops every entry it kept and moves on by `n`.
    fn drop_entries(&self, name: &str, n: i64) {
        let mut snaps = self.snaps.lock().unwrap();
        let snap = snaps
            .entry(ChangeStripes::stripe_of(name))
            .or_insert_with(empty);
        snap.generation = snap.generation.saturating_add(n);
        snap.oldest_kept = snap.generation.saturating_add(1);
        snap.changed.clear();
    }

    fn reads(&self) -> usize {
        self.reads.lock().unwrap().len()
    }
}

impl Stripes for Arc<World> {
    fn read(&self, stripe: usize) -> Result<Snapshot, String> {
        self.reads.lock().unwrap().push(stripe);
        if self.failing.lock().unwrap().contains(&stripe) {
            return Err("unreachable".into());
        }
        Ok(self
            .snaps
            .lock()
            .unwrap()
            .get(&stripe)
            .cloned()
            .unwrap_or_else(empty))
    }
}

/// Descriptors: indexes gone, indexes whose read fails, and every index
/// looked up.
#[derive(Default)]
struct Descriptors {
    gone: Mutex<BTreeSet<String>>,
    failing: Mutex<BTreeSet<String>>,
    looked: Mutex<Vec<String>>,
}

impl Descriptors {
    fn looked(&self) -> Vec<String> {
        std::mem::take(&mut *self.looked.lock().unwrap())
    }
}

impl Lookups for Arc<Descriptors> {
    fn looks(&self, held: &[HeldShard]) -> Looks {
        let mut looks = Looks::default();
        let mut seen = BTreeSet::new();
        for (shard, index) in held {
            let name = index.as_deref().unwrap().to_owned();
            if seen.insert(name.clone()) {
                self.looked.lock().unwrap().push(name.clone());
            }
            if self.failing.lock().unwrap().contains(&name) {
                looks.failed.push(shard.clone());
            } else if self.gone.lock().unwrap().contains(&name) {
                looks.gone.push(shard.clone());
            }
        }
        looks
    }
}

/// Held copies: shards, and those being answered.
#[derive(Default)]
struct Copies {
    shards: Mutex<Vec<HeldShard>>,
    answering: Mutex<BTreeSet<String>>,
}

impl Copies {
    fn hold(&self, shard: &str, index: Option<&str>) {
        self.shards
            .lock()
            .unwrap()
            .push((shard.to_owned(), index.map(Arc::from)));
    }

    fn has(&self, shard: &str) -> bool {
        self.shards.lock().unwrap().iter().any(|(s, _)| s == shard)
    }
}

impl Held for Copies {
    fn held_shards(&self) -> Vec<HeldShard> {
        self.shards.lock().unwrap().clone()
    }

    fn release_untouched_since(&self, shard: &str, _: Instant) -> bool {
        if self.answering.lock().unwrap().contains(shard) {
            return false;
        }
        self.shards.lock().unwrap().retain(|(s, _)| s != shard);
        true
    }

    fn holds(&self, shard: &str) -> bool {
        self.has(shard) || self.answering.lock().unwrap().contains(shard)
    }
}

/// The record: the lines it names.
#[derive(Default)]
struct Lines(Mutex<BTreeSet<String>>);

impl Record for Lines {
    fn prune(&self, held: &dyn Fn(&str) -> bool) -> Result<usize, String> {
        let mut lines = self.0.lock().unwrap();
        let before = lines.len();
        lines.retain(|l| held(l));
        Ok(before.saturating_sub(lines.len()))
    }
}

struct Rig {
    world: Arc<World>,
    descriptors: Arc<Descriptors>,
    copies: Arc<Copies>,
    lines: Arc<Lines>,
    watch: Watch,
}

fn rig() -> Rig {
    let (world, descriptors) = (Arc::new(World::default()), Arc::new(Descriptors::default()));
    let (copies, lines) = (Arc::new(Copies::default()), Arc::new(Lines::default()));
    let watch = Watch::new(
        Box::new(Arc::clone(&world)),
        Box::new(Arc::clone(&descriptors)),
        Arc::clone(&copies) as Arc<dyn Held>,
        Arc::clone(&lines) as Arc<dyn Record>,
    );
    Rig {
        world,
        descriptors,
        copies,
        lines,
        watch,
    }
}

impl Rig {
    fn pass(&self) {
        self.watch.pass(Instant::now(), STEP);
    }

    fn delete(&self, name: &str) {
        self.world.bump(name, true);
        self.descriptors
            .gone
            .lock()
            .unwrap()
            .insert(name.to_owned());
        self.world.bump(name, false);
    }
}

/// `n` index names that all hash to one stripe.
fn same_stripe(n: usize) -> Vec<String> {
    let stripe = ChangeStripes::stripe_of("i0");
    (0..)
        .map(|i| format!("i{i}"))
        .filter(|n| ChangeStripes::stripe_of(n) == stripe)
        .take(n)
        .collect()
}

// docs/specs/ebs-node-gc AC-3
#[test]
fn a_node_holding_nothing_reads_nothing_and_an_idle_pass_looks_nothing_up() {
    let r = rig();
    r.pass();
    assert_eq!((r.world.reads(), r.descriptors.looked().len()), (0, 0));
    r.copies.hold("u1/0", Some("logs"));
    r.copies.hold("u1/1", Some("logs"));
    r.watch.mark();
    assert_eq!(r.world.reads(), 1, "one stripe: one index's");
    r.pass();
    r.pass();
    assert_eq!(r.world.reads(), 3, "one read a pass");
    assert!(r.descriptors.looked().is_empty(), "nothing changed");
    assert_eq!(r.watch.stats().passes.load(Relaxed), 3);
}

// docs/specs/ebs-node-gc AC-1 and AC-9
#[test]
fn a_held_index_deleted_is_let_go_at_the_next_pass_and_its_lines_removed() {
    let r = rig();
    r.copies.hold("u1/0", Some("logs"));
    r.copies.hold("u2/0", Some("other"));
    r.lines
        .0
        .lock()
        .unwrap()
        .extend(["u1/0".into(), "u2/0".into()]);
    r.watch.mark();
    r.delete("logs");
    r.pass();
    assert_eq!(r.descriptors.looked(), ["logs"], "only the changed name");
    assert!(!r.copies.has("u1/0") && r.copies.has("u2/0"));
    assert_eq!(
        *r.lines.0.lock().unwrap(),
        BTreeSet::from(["u2/0".to_owned()])
    );
    assert_eq!(r.watch.stats().released.load(Relaxed), 1);
    assert_eq!(r.watch.stats().lines_removed.load(Relaxed), 1);
    r.pass();
    assert!(r.descriptors.looked().is_empty(), "the mark moved on");
}

// docs/specs/ebs-node-gc AC-2
#[test]
fn a_shard_being_answered_is_kept_and_let_go_at_a_later_pass() {
    let r = rig();
    r.copies.hold("u1/0", Some("logs"));
    r.watch.mark();
    r.delete("logs");
    r.copies.answering.lock().unwrap().insert("u1/0".into());
    r.pass();
    assert!(r.copies.has("u1/0"));
    assert_eq!(r.watch.stats().kept.load(Relaxed), 1);
    r.copies.answering.lock().unwrap().clear();
    r.pass();
    assert_eq!(r.descriptors.looked(), ["logs", "logs"], "looked again");
    assert!(!r.copies.has("u1/0"));
}

// docs/specs/ebs-node-gc AC-4
#[test]
fn a_settings_update_is_looked_up_once_and_kept_and_a_recreated_name_is_let_go() {
    let r = rig();
    r.copies.hold("u1/0", Some("logs"));
    r.watch.mark();
    r.world.bump("logs", false);
    r.pass();
    assert_eq!(r.descriptors.looked(), ["logs"]);
    assert!(r.copies.has("u1/0"));
    r.pass();
    assert!(r.descriptors.looked().is_empty());
    // Deleted and created again: the look-up answers another uuid, gone.
    r.world.bump("logs", true);
    r.world.bump("logs", false);
    r.descriptors.gone.lock().unwrap().insert("logs".into());
    r.pass();
    assert!(!r.copies.has("u1/0"));
}

// docs/specs/ebs-node-gc AC-5
#[test]
fn a_newly_held_name_is_looked_up_once_and_a_delete_after_the_marks_is_seen() {
    let r = rig();
    // Three names of one stripe, so the new ones meet a mark.
    let names = same_stripe(3);
    r.copies.hold("u1/0", Some(&names[0]));
    // Deleted before the marks, while nothing of it was held.
    r.delete(&names[1]);
    r.watch.mark();
    // The start's own look-up came after the marks; the delete after it.
    r.delete(&names[0]);
    // A stale writer's confirmation of the index deleted before the marks:
    // the stripe still names it.
    r.copies.hold("u9/0", Some(&names[1]));
    r.pass();
    let mut looked = r.descriptors.looked();
    looked.sort();
    assert_eq!(looked, [names[0].clone(), names[1].clone()]);
    assert!(!r.copies.has("u1/0") && !r.copies.has("u9/0"));
    // Newly held, and its stripe names it at no generation: no look-up.
    r.copies.hold("u3/0", Some(&names[2]));
    r.pass();
    assert!(r.descriptors.looked().is_empty());
    // Changed later: looked up once.
    r.world.bump(&names[2], false);
    r.pass();
    assert_eq!(r.descriptors.looked(), [names[2].clone()]);
    r.pass();
    assert!(r.descriptors.looked().is_empty());
}

// docs/specs/ebs-node-gc AC-6
#[test]
fn dropped_changes_look_up_every_name_of_the_stripe_the_rest_at_the_next_pass() {
    let r = rig();
    let names = same_stripe(MAX_LOOKUPS + 6);
    for (i, name) in names.iter().enumerate() {
        r.copies.hold(&format!("u{i}/0"), Some(name));
    }
    r.watch.mark();
    r.world.drop_entries(&names[0], 300);
    r.pass();
    let first: BTreeSet<String> = r.descriptors.looked().into_iter().collect();
    assert_eq!(first.len(), MAX_LOOKUPS);
    assert_eq!(r.watch.stats().dropped.load(Relaxed), 1);
    r.pass();
    let mut looked = r.descriptors.looked();
    looked.sort();
    let mut rest: Vec<String> = names
        .iter()
        .filter(|n| !first.contains(*n))
        .cloned()
        .collect();
    rest.sort();
    // The names past the cap; no name of the first pass again.
    assert_eq!(looked, rest, "the rest carried over");
    r.pass();
    assert!(
        r.descriptors.looked().is_empty(),
        "resolved: the mark moved"
    );
    assert_eq!(r.watch.stats().dropped.load(Relaxed), 2, "a pass each");
    // A name of a stripe with no mark yet is not a drop.
    let other = (0..)
        .map(|i| format!("x{i}"))
        .find(|n| ChangeStripes::stripe_of(n) != ChangeStripes::stripe_of(&names[0]))
        .unwrap();
    r.copies.shards.lock().unwrap().truncate(2);
    r.copies.hold("x/0", Some(&other));
    r.world.bump(&other, false);
    r.pass();
    assert_eq!(r.descriptors.looked(), std::slice::from_ref(&other));
    assert_eq!(r.watch.stats().dropped.load(Relaxed), 2);
    // Its epoch moving is the same.
    r.world
        .snaps
        .lock()
        .unwrap()
        .values_mut()
        .for_each(|s| s.epoch = s.epoch.saturating_add(1));
    r.pass();
    assert_eq!(r.descriptors.looked().len(), 3);
    assert_eq!(r.watch.stats().dropped.load(Relaxed), 3);
}

// docs/specs/ebs-node-gc AC-7
#[test]
fn a_pending_delete_with_a_live_descriptor_is_looked_up_on_a_backoff() {
    let r = rig();
    r.copies.hold("u1/0", Some("logs"));
    r.watch.mark();
    // A delete whose applied entry never came, its descriptor still live.
    r.world.bump("logs", true);
    let start = Instant::now();
    let mut looks = 0;
    for minute in 0..(24 * 60) {
        r.watch.pass(start + Duration::from_secs(60 * minute), STEP);
        looks += r.descriptors.looked().len();
    }
    // At 5, 10, 20, 40 ... minutes after the first: under 10 in a day.
    assert!((2..10).contains(&looks), "{looks} look-ups in a day");
    // Applied at last: looked up at once and let go.
    r.descriptors.gone.lock().unwrap().insert("logs".into());
    r.world.bump("logs", false);
    r.watch.pass(start + Duration::from_secs(86_400), STEP);
    assert!(!r.copies.has("u1/0"));
}

// docs/specs/ebs-node-gc AC-7
#[test]
fn a_delete_pending_before_the_marks_is_looked_up_at_the_first_pass() {
    let r = rig();
    r.copies.hold("u1/0", Some("logs"));
    // The deleter wrote its pending entry and stopped before the applied
    // one; the start found the descriptor live.
    r.world.bump("logs", true);
    r.watch.mark();
    r.pass();
    assert_eq!(r.descriptors.looked(), ["logs"]);
    r.pass();
    assert!(r.descriptors.looked().is_empty(), "then on the backoff");
    r.descriptors.gone.lock().unwrap().insert("logs".into());
    r.watch.pass(Instant::now() + STEP, STEP);
    assert!(!r.copies.has("u1/0"));
    // A backoff outlives no held name.
    r.copies.hold("u2/0", Some("metrics"));
    r.world.bump("metrics", true);
    r.pass();
    assert_eq!(r.watch.state().backoff.len(), 1);
    r.copies.shards.lock().unwrap().clear();
    r.copies.hold("u3/0", Some("other"));
    r.pass();
    assert!(r.watch.state().backoff.is_empty());
}

// docs/specs/ebs-node-gc AC-8
#[test]
fn a_failed_read_keeps_every_shard_and_the_mark_for_the_next_pass() {
    let r = rig();
    r.copies.hold("u1/0", Some("logs"));
    r.watch.mark();
    r.delete("logs");
    let stripe = ChangeStripes::stripe_of("logs");
    r.world.failing.lock().unwrap().insert(stripe);
    r.pass();
    assert!(r.descriptors.looked().is_empty() && r.copies.has("u1/0"));
    assert_eq!(r.watch.stats().stripe_failures.load(Relaxed), 1);
    r.world.failing.lock().unwrap().clear();
    r.descriptors.failing.lock().unwrap().insert("logs".into());
    r.pass();
    assert_eq!(r.descriptors.looked(), ["logs"]);
    assert!(r.copies.has("u1/0"), "a failed look-up keeps it");
    assert_eq!(r.watch.stats().lookup_failures.load(Relaxed), 1);
    r.descriptors.failing.lock().unwrap().clear();
    r.pass();
    assert!(!r.copies.has("u1/0"), "the mark was held");
}

// docs/specs/ebs-node-gc AC-10 and AC-11
#[test]
fn unnamed_shards_are_kept_and_counted_and_off_runs_nothing() {
    let r = rig();
    r.copies.hold("u1/0", None);
    r.pass();
    assert_eq!(r.watch.stats().unnamed.load(Relaxed), 1);
    assert_eq!((r.world.reads(), r.descriptors.looked().len()), (0, 0));
    assert!(r.copies.has("u1/0"));
    let now = Instant::now();
    assert!(!r.watch.tick(None, now), "off");
    assert!(r.watch.tick(Some(STEP), now), "the first tick runs");
    assert!(!r.watch.tick(Some(STEP), now + STEP / 2));
    assert!(r.watch.tick(Some(STEP), now + STEP));
    // A tiny interval is read as the shortest.
    assert!(!r.watch.tick(
        Some(Duration::from_millis(1)),
        now + STEP + Duration::from_secs(1)
    ));
}

// docs/specs/ebs-node-gc AC-11
#[test]
fn the_interval_follows_the_register_and_zero_turns_it_off() {
    let read = |value: &str| {
        let register: std::collections::BTreeMap<String, String> = [(
            "serverless.copies.gc.interval_millis".to_owned(),
            value.to_owned(),
        )]
        .into();
        super::interval(&register)
    };
    let empty: std::collections::BTreeMap<String, String> = Default::default();
    assert_eq!(super::interval(&empty), Some(STEP), "five minutes");
    assert_eq!(read("60000"), Some(Duration::from_secs(60)));
    assert_eq!(read("0"), None);
    assert_eq!(read("-1"), Some(STEP), "refused: the default");
}
