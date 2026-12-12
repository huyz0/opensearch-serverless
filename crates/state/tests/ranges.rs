//! The register seam over a root group and range groups, in the
//! simulation (docs/specs/ebs-state-role AC-30, ADR 0906): keys route by
//! the map, a split commits through the root, an aborted or stopped split
//! is taken back or resumed, and a parent that shrinks too early loses keys.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use oss_blob::BlobError;
use oss_blob::register::SwapOutcome;
use oss_blob::state::StateStore;
use oss_state::command::{Op, Reply};
use oss_state::ranges::{Groups, ROOT, RangeStore, SplitOutcome};
use oss_state::sim::{Req, SimConfig, SimStore};
use oss_state::wire::Request;

struct World {
    groups: Mutex<HashMap<u64, Arc<SimStore>>>,
    seed: u64,
    draws: AtomicU64,
    child_fails: AtomicBool,
    // Reads of group 2 answered `Moving` while this is above zero.
    moving: AtomicU64,
    rough: bool,
}

fn cfg(seed: u64, rough: bool) -> SimConfig {
    let mut c = SimConfig::new(seed);
    if rough {
        c.drop = 30;
        c.dup = 20;
        c.delay = (1, 5);
        c.segment_bytes = 4_096;
        c.snapshot_every = 20;
        c.snapshot_chunk = 400;
    }
    c
}

impl World {
    fn new(seed: u64, rough: bool) -> Arc<Self> {
        let w = Arc::new(Self {
            groups: Mutex::new(HashMap::new()),
            seed,
            draws: AtomicU64::new(1),
            child_fails: AtomicBool::new(false),
            moving: AtomicU64::new(0),
            rough,
        });
        for id in [ROOT, 2] {
            w.groups
                .lock()
                .unwrap()
                .insert(id, Arc::new(SimStore::with(cfg(seed ^ id, rough))));
        }
        w
    }

    fn group(&self, id: u64) -> Option<Arc<SimStore>> {
        self.groups.lock().unwrap().get(&id).cloned()
    }
}

// The seam's groups are the world's, behind a type this crate owns.
#[derive(Clone)]
struct W(Arc<World>);

impl Groups for W {
    fn exchange(&self, group: u64, request: &Request) -> Option<Reply> {
        let g = self.0.group(group)?;
        if group == 2
            && matches!(
                request,
                Request::Query(oss_state::command::Query::Get { .. })
            )
            && self
                .0
                .moving
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
        {
            return Some(Reply::Moving {
                at: "m".into(),
                child: 9,
            });
        }
        let body = match request {
            Request::Op(op) => Req::Op(op.clone()),
            Request::Query(q) => Req::Query(q.clone()),
        };
        g.raw(body).ok()
    }

    fn draw(&self) -> Option<u64> {
        let n = self.0.draws.fetch_add(1, Ordering::SeqCst);
        Some(n.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ self.0.seed)
    }

    fn start_child(&self, parent: u64, child: u64) -> bool {
        self.0.start_child(parent, child)
    }
}

impl World {
    fn start_child(&self, parent: u64, child: u64) -> bool {
        if self.child_fails.load(Ordering::SeqCst) {
            return false;
        }
        if let Some(c) = self.group(child) {
            return c.with_sim(|s| s.leader().is_some());
        }
        let Some(p) = self.group(parent) else {
            return false;
        };
        // The cuts of the parent's replicas that applied the split.
        let cuts: Vec<_> = p.with_sim(|s| {
            (0..3)
                .filter_map(|id| s.raft(id).and_then(|r| r.kv().cut_child()))
                .collect()
        });
        if cuts.len() < 2 {
            return false;
        }
        let mut c = cfg(self.seed ^ child, self.rough);
        c.nodes = 3;
        c.seeds = (0..3usize)
            .map(|i| cuts[i.checked_rem(cuts.len()).unwrap_or(0)].clone())
            .collect();
        let store = Arc::new(SimStore::with(c));
        store.with_sim(|s| {
            for _ in 0..800 {
                s.advance();
            }
        });
        let up = store.with_sim(|s| s.leader().is_some());
        self.groups.lock().unwrap().insert(child, store);
        up
    }
}

// A lost message is a timeout the simulation does not resend; reads and
// the idempotent steps of a split are simply asked again.
fn retry<T, E>(mut f: impl FnMut() -> Result<T, E>) -> Result<T, E> {
    let mut last = f();
    for _ in 0..12 {
        if last.is_ok() {
            break;
        }
        last = f();
    }
    last
}

fn put(store: &RangeStore<W>, key: &str, value: &[u8]) -> bool {
    matches!(store.create(key, value), Ok(SwapOutcome::Applied(_)))
}

fn get(store: &RangeStore<W>, key: &str) -> Option<Vec<u8>> {
    let mut buf = [0u8; 64];
    let r = retry(|| store.read(key, &mut buf)).ok()??;
    Some(buf[..r.len].to_vec())
}

fn listed(store: &RangeStore<W>, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut page = Vec::new();
        let mut tries: u32 = 0;
        let p = loop {
            // LIST: a listing of the in-simulation registers, no object store.
            page.clear();
            match store.list(prefix, after.as_deref(), 7, &mut |k, _| {
                page.push(k.to_owned())
            }) {
                Ok(p) => break p,
                // a lost request is not resent by the simulated store
                Err(BlobError::Unavailable) if tries < 20 => tries = tries.saturating_add(1),
                Err(e) => panic!("a page after {after:?}: {e:?}"),
            }
        };
        out.extend(page.iter().cloned());
        match page.last() {
            Some(last) if p.truncated => after = Some(last.clone()),
            _ => return out,
        }
    }
}

fn letters() -> Vec<String> {
    ('a'..='z').map(|c| c.to_string()).collect()
}

fn started(seed: u64) -> (Arc<World>, RangeStore<W>) {
    let w = World::new(seed, false);
    let store = RangeStore::new(W(Arc::clone(&w)));
    store.bootstrap(2).expect("bootstrap");
    (w, store)
}

#[test]
fn keys_route_across_a_split_and_a_listing_walks_both_ranges_in_order() {
    let (_w, store) = started(1);
    for k in letters() {
        assert!(put(&store, &k, k.as_bytes()), "{k}");
    }
    store.begin_split(2, "m", 3, vec![0, 1, 2]).unwrap();
    assert_eq!(store.finish_split(2).unwrap(), SplitOutcome::Committed);
    // The map now names two ranges; every key reads back from its own.
    for k in letters() {
        assert_eq!(get(&store, &k), Some(k.as_bytes().to_vec()), "{k}");
    }
    assert_eq!(listed(&store, ""), letters());
    assert_eq!(listed(&store, "n"), ["n"]);
    // The halves are separate groups: the parent holds a..l only.
    let low = store.range_of(2).unwrap();
    assert_eq!(low.end.as_deref(), Some("m"));
    let high = store.range_of(3).unwrap();
    assert_eq!((high.start.as_str(), high.end), ("m", None));
    // Writes, swaps and deletes keep working on both sides.
    assert!(put(&store, "ba", b"x"));
    assert!(put(&store, "za", b"y"));
    let mut buf = [0u8; 8];
    let r = store.read("n", &mut buf).unwrap().unwrap();
    assert!(matches!(
        store.swap("n", r.generation, b"N").unwrap(),
        SwapOutcome::Applied(_)
    ));
    assert!(
        store
            .delete("z", store.read("z", &mut buf).unwrap().unwrap().generation)
            .unwrap()
    );
    assert_eq!(get(&store, "n"), Some(b"N".to_vec()));
    assert_eq!(get(&store, "z"), None);
    let all = listed(&store, "");
    assert!(
        all.windows(2).all(|w| w[0] < w[1]),
        "ordered, no duplicates"
    );
    assert!(all.contains(&"ba".to_owned()) && all.contains(&"za".to_owned()));
    assert!(!all.contains(&"z".to_owned()));
}

#[test]
fn the_frozen_half_is_unavailable_while_the_split_runs_and_the_lower_half_is_served() {
    let (_w, store) = started(2);
    for k in letters() {
        assert!(put(&store, &k, k.as_bytes()));
    }
    store.begin_split(2, "m", 3, vec![0, 1, 2]).unwrap();
    // A write above the split key finds the range frozen: an error, nothing
    // applied; below it the range serves.
    assert!(store.create("n2", b"v").is_err());
    assert!(put(&store, "c2", b"v"));
    assert_eq!(get(&store, "c"), Some(b"c".to_vec()));
    assert!(store.read("n", &mut [0u8; 8]).is_err());
    assert_eq!(store.finish_split(2).unwrap(), SplitOutcome::Committed);
    assert_eq!(get(&store, "n"), Some(b"n".to_vec()));
    assert!(put(&store, "n2", b"v"));
    assert_eq!(get(&store, "n2"), Some(b"v".to_vec()));
}

#[test]
fn a_child_that_never_serves_is_aborted_and_the_parent_serves_everything_again() {
    let (w, store) = started(3);
    for k in letters() {
        assert!(put(&store, &k, k.as_bytes()));
    }
    w.child_fails.store(true, Ordering::SeqCst);
    store.begin_split(2, "m", 3, vec![0, 1, 2]).unwrap();
    assert_eq!(store.finish_split(2).unwrap(), SplitOutcome::Waiting);
    assert_eq!(store.abort_split(2).unwrap(), SplitOutcome::Cancelled);
    assert_eq!(store.finish_split(2).unwrap(), SplitOutcome::Idle);
    for k in letters() {
        assert_eq!(get(&store, &k), Some(k.as_bytes().to_vec()), "{k}");
    }
    assert!(put(&store, "n2", b"v"));
    // The abort cleared its tombstone: the same split key splits again once
    // the child can serve, with a new child id.
    w.child_fails.store(false, Ordering::SeqCst);
    store.begin_split(2, "m", 4, vec![0, 1, 2]).unwrap();
    assert_eq!(store.finish_split(2).unwrap(), SplitOutcome::Committed);
    assert_eq!(store.range_of(2).unwrap().end.as_deref(), Some("m"));
    assert_eq!(listed(&store, "").len(), 27);
    // A split key too long for the root map key is refused up front.
    let long = "x".repeat(oss_state::ranges::MAX_SPLIT_AT + 1);
    assert!(store.begin_split(4, &long, 6, vec![0, 1, 2]).is_err());
}

#[test]
fn a_split_whose_driver_stopped_after_the_root_create_is_resumed_by_another() {
    let (w, store) = started(4);
    for k in letters() {
        assert!(put(&store, &k, k.as_bytes()));
    }
    store.begin_split(2, "m", 3, vec![0, 1, 2]).unwrap();
    // The first driver made the child and committed in the root, then died.
    assert!(w.start_child(2, 3));
    let wg = W(Arc::clone(&w));
    let create = Request::Op(Op::Create {
        key: "ranges/m".into(),
        value: 3u64.to_le_bytes().to_vec(),
        rand: 99,
    });
    assert!(matches!(
        wg.exchange(ROOT, &create),
        Some(Reply::Swap(SwapOutcome::Applied(_)))
    ));
    // A new driver with a cold cache finishes it.
    let other = RangeStore::new(W(Arc::clone(&w)));
    assert_eq!(other.finish_split(2).unwrap(), SplitOutcome::Committed);
    for k in letters() {
        assert_eq!(get(&other, &k), Some(k.as_bytes().to_vec()), "{k}");
    }
    assert_eq!(listed(&other, ""), letters());
}

#[test]
fn a_parent_that_shrinks_before_the_child_serves_loses_the_upper_half() {
    let w = World::new(5, false);
    let good = RangeStore::new(W(Arc::clone(&w)));
    good.bootstrap(2).unwrap();
    for k in letters() {
        assert!(put(&good, &k, k.as_bytes()));
    }
    let bad = RangeStore::new(W(Arc::clone(&w))).with_shrink_early();
    bad.begin_split(2, "m", 3, vec![0, 1, 2]).unwrap();
    bad.finish_split(2).unwrap();
    let kept = letters()
        .iter()
        .filter(|k| get(&good, k) == Some(k.as_bytes().to_vec()))
        .count();
    assert!(kept < 26, "the planted fault must lose keys: kept {kept}");
}

#[test]
fn splits_under_message_faults_and_crashes_lose_no_acknowledged_key() {
    for seed in 0..6 {
        let w = World::new(seed + 100, true);
        let store = RangeStore::new(W(Arc::clone(&w)));
        retry(|| store.bootstrap(2)).expect("bootstrap");
        let mut model: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
        let mut writes = |store: &RangeStore<W>, from: u32, n: u32| {
            for i in from..from + n {
                let key = format!("{}{i:02}", char::from(b'a' + u8::try_from(i % 26).unwrap()));
                let value = format!("v{i}").into_bytes();
                match store.create(&key, &value) {
                    Ok(SwapOutcome::Applied(_)) => {
                        model.insert(key, Some(value));
                    }
                    Ok(SwapOutcome::Conflict(_)) => {}
                    // The answer was lost: the write may have applied.
                    Err(_) => {
                        model.insert(key, None);
                    }
                }
            }
        };
        writes(&store, 0, 40);
        // A replica of the parent crashes, then the split runs.
        w.group(2).unwrap().with_sim(|s| s.crash(1));
        let _ = retry(|| store.begin_split(2, "m", 3, vec![0, 1, 2]));
        let mut done = false;
        for _ in 0..6 {
            match store.finish_split(2) {
                Ok(SplitOutcome::Committed) => {
                    done = true;
                    break;
                }
                Ok(SplitOutcome::Idle) => {
                    done = true;
                    break;
                }
                _ => {}
            }
        }
        w.group(2).unwrap().with_sim(|s| s.restart(1));
        assert!(done, "seed {seed}: the split did not finish");
        writes(&store, 40, 40);
        let sure: Vec<(&String, &Vec<u8>)> = model
            .iter()
            .filter_map(|(k, v)| v.as_ref().map(|v| (k, v)))
            .collect();
        assert!(sure.len() > 40, "seed {seed}: too few acknowledged writes");
        for (k, v) in &sure {
            assert_eq!(get(&store, k).as_ref(), Some(*v), "seed {seed}: {k}");
        }
        let all = listed(&store, "");
        assert!(all.windows(2).all(|w| w[0] < w[1]), "seed {seed}: order");
        for (k, _) in &sure {
            assert!(all.contains(k), "seed {seed}: {k} missing from the listing");
        }
    }
}

#[test]
fn a_listing_with_a_stale_map_after_another_client_split_is_not_short() {
    let (w, store) = started(7);
    for k in letters() {
        assert!(put(&store, &k, k.as_bytes()));
    }
    // Warm this client's map, then split and shrink through another client.
    assert_eq!(listed(&store, "").len(), 26);
    let other = RangeStore::new(W(Arc::clone(&w)));
    other.reload().unwrap();
    other.begin_split(2, "m", 3, vec![0, 1, 2]).unwrap();
    assert_eq!(other.finish_split(2).unwrap(), SplitOutcome::Committed);
    assert_eq!(listed(&store, "").len(), 26);
}

#[test]
fn a_store_with_a_first_range_makes_it_when_the_root_has_no_map_and_refuses_map_keys() {
    let w = World::new(5, false);
    let store = RangeStore::new(W(Arc::clone(&w))).with_first_range(2);
    // Nothing was bootstrapped: the first write makes group 2 the range.
    let mut made = false;
    for _ in 0..12 {
        made = matches!(store.create("a", b"1"), Ok(SwapOutcome::Applied(_)));
        if made {
            break;
        }
    }
    assert!(made);
    // A second node's store finds the same map and bootstraps nothing new.
    let other = RangeStore::new(W(Arc::clone(&w))).with_first_range(2);
    assert_eq!(get(&other, "a").as_deref(), Some(&b"1"[..]));
    // The map's own keys are not the plugins' to write.
    assert!(matches!(
        store.create("ranges/zzz", b"x"),
        Err(BlobError::InvalidArgument(_))
    ));
    // Without a first range an empty root is unavailable, not made up.
    let bare = RangeStore::new(W(World::new(6, false)));
    assert!(bare.create("a", b"1").is_err());
}

#[test]
fn two_stores_that_start_at_once_on_an_empty_root_make_one_range() {
    let w = World::new(7, false);
    let handles: Vec<_> = ["a", "b"]
        .into_iter()
        .map(|k| {
            let w = Arc::clone(&w);
            std::thread::spawn(move || {
                let store = RangeStore::new(W(w)).with_first_range(2);
                for _ in 0..30 {
                    if matches!(store.create(k, k.as_bytes()), Ok(SwapOutcome::Applied(_))) {
                        return true;
                    }
                }
                false
            })
        })
        .collect();
    for h in handles {
        assert!(h.join().unwrap());
    }
    let reader = RangeStore::new(W(Arc::clone(&w)));
    assert_eq!(get(&reader, "a").as_deref(), Some(&b"a"[..]));
    assert_eq!(get(&reader, "b").as_deref(), Some(&b"b"[..]));
    // One map entry: the first range.
    assert_eq!(reader.range_of(2).unwrap().start, "");
}

#[test]
fn a_moving_answer_is_retried_after_a_pause_and_then_served() {
    let (w, store) = started(9);
    assert!(put(&store, "a", b"1"));
    w.moving.store(3, Ordering::SeqCst);
    let begun = std::time::Instant::now();
    // The pauses are 10, 20 and 30 ms: the read waits them out and then
    // gets its answer.
    assert_eq!(get(&store, "a").as_deref(), Some(&b"1"[..]));
    assert!(begun.elapsed() >= std::time::Duration::from_millis(60));
    assert_eq!(w.moving.load(Ordering::SeqCst), 0);
}
