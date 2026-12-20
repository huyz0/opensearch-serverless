//! Where a client looks for a placed data group ([ADR 0909] P4): the pool
//! in group 1, read on first use and again (at most once a second) when a
//! hint names an id the client does not know or a call found no member, so
//! a client asks a group's likely replicas first without writing their
//! names anywhere. A stale pool costs a hop, never a wrong answer: Raft and
//! the range bounds decide.
//!
//! [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_state::command::Query;
use oss_state::wire::Request;
use oss_state::{NodeId, Reply};

use super::client::Group;
use super::pool::{POOL_KEY, Pool, parse, ranking, target};

/// The shortest time between two reads of the pool.
const READ_EVERY: Duration = Duration::from_secs(1);

/// Candidates a group takes from the pool beyond its `r` replicas.
const SPARE: usize = 2;

// What was read, and when: a version that moves on every change.
#[derive(Default)]
struct Held {
    at: Option<Instant>,
    reading: bool,
    stale: bool,
    pool: Option<Arc<Pool>>,
    version: u64,
}

/// Group 1, asked for the pool by a deadline.
trait RootRead: Send + Sync {
    fn read(&self, request: &Request, deadline: Instant) -> Option<Reply>;
}

impl RootRead for Group {
    fn read(&self, request: &Request, deadline: Instant) -> Option<Reply> {
        self.exchange_by(request, Some(deadline))
    }
}

// A group 1 that answers in its own time (tests' stand-ins).
#[cfg(test)]
struct Unbounded(Box<dyn oss_state::store::Exchange>);

#[cfg(test)]
impl RootRead for Unbounded {
    fn read(&self, request: &Request, _deadline: Instant) -> Option<Reply> {
        self.0.exchange(request)
    }
}

/// The pool as this node's clients know it.
pub struct Places {
    root: Box<dyn RootRead>,
    held: Mutex<Held>,
}

impl Places {
    /// Places read through `root`, a client of group 1.
    #[must_use]
    pub fn new(root: Group) -> Self {
        Self {
            root: Box::new(root),
            held: Mutex::new(Held::default()),
        }
    }

    #[cfg(test)]
    pub(super) fn over(root: Box<dyn oss_state::store::Exchange>) -> Self {
        Self {
            root: Box::new(Unbounded(root)),
            held: Mutex::new(Held::default()),
        }
    }

    /// Reads the pool again unless it was read within a second, another
    /// read is under way or `deadline` passed; true when it changed. No
    /// lock is held while group 1 is asked: callers keep the pool known.
    pub fn refresh(&self, deadline: Instant) -> bool {
        {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            if held.reading
                || held.at.is_some_and(|at| at.elapsed() < READ_EVERY)
                || Instant::now() >= deadline
            {
                return false;
            }
            held.reading = true;
            held.stale = false;
            held.at = Some(Instant::now());
        }
        let ask = Request::Query(Query::Get {
            key: POOL_KEY.to_owned(),
        });
        let read = match self.root.read(&ask, deadline) {
            Some(Reply::Value(Some((_, bytes)))) => Some(parse(&bytes).map(Arc::new)),
            Some(Reply::Value(None)) => Some(None),
            // No answer: keep what was known.
            _ => None,
        };
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.reading = false;
        let Some(pool) = read else {
            return false;
        };
        if held.pool == pool {
            return false;
        }
        held.pool = pool;
        held.version = held.version.wrapping_add(1);
        true
    }

    /// Lets the next use read the pool again (after a call found no member).
    pub fn expire(&self) {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stale = true;
    }

    /// The pool and its version, read on first use and after
    /// [`Self::expire`] (at most once a second).
    #[must_use]
    pub fn pool(&self) -> (u64, Option<Arc<Pool>>) {
        self.pool_by(
            Instant::now()
                .checked_add(READ_EVERY.saturating_mul(5))
                .unwrap_or_else(Instant::now),
        )
    }

    /// As [`Places::pool`], waiting for group 1 no later than `by`.
    #[must_use]
    pub fn pool_by(&self, by: Instant) -> (u64, Option<Arc<Pool>>) {
        let due = {
            let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            held.at.is_none() || held.stale
        };
        if due {
            self.refresh(by);
        }
        let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        (held.version, held.pool.clone())
    }

    /// The nodes most likely to hold `group` in `pool`: its target, then the
    /// next in its ranking, `r + 2` in all.
    #[must_use]
    pub fn likely(pool: &Pool, group: u64) -> Vec<(NodeId, String)> {
        let none = BTreeSet::new();
        let mut ids = target(pool, group, &none);
        for e in ranking(pool, group, &none) {
            if ids.len() >= pool.replicas.saturating_add(SPARE) {
                break;
            }
            if !ids.contains(&e.id) {
                ids.push(e.id);
            }
        }
        // ALLOC: at most r + 2 entries, r at most 7.
        ids.into_iter()
            .filter_map(|id| Some((id, pool.node_of(id)?.to_owned())))
            .collect()
    }

    /// The node the pool gives `id`.
    #[must_use]
    pub fn name_of(&self, id: NodeId) -> Option<String> {
        self.pool().1?.node_of(id).map(str::to_owned)
    }

    /// As [`Places::name_of`], waiting for group 1 no later than `by`.
    #[must_use]
    pub fn name_of_by(&self, id: NodeId, by: Instant) -> Option<String> {
        self.pool_by(by).1?.node_of(id).map(str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use oss_state::store::Exchange;

    // Group 1 answering with whatever `value` holds, counting the asks.
    struct Root {
        value: Mutex<Option<Option<Vec<u8>>>>,
        asked: Arc<AtomicUsize>,
    }

    impl Exchange for Root {
        fn exchange(&self, _request: &Request) -> Option<Reply> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let v = self.value.lock().unwrap().clone()?;
            Some(Reply::Value(v.map(|b| (1, b))))
        }

        fn draw(&self) -> Option<u64> {
            Some(1)
        }
    }

    fn places(value: Option<Option<&[u8]>>) -> (Places, Arc<AtomicUsize>, Arc<Places>) {
        let asked = Arc::new(AtomicUsize::new(0));
        let root = Root {
            value: Mutex::new(value.map(|v| v.map(<[u8]>::to_vec))),
            asked: Arc::clone(&asked),
        };
        let p = Places::over(Box::new(root));
        let spare = Arc::new(Places::over(Box::new(Root {
            value: Mutex::new(None),
            asked: Arc::new(AtomicUsize::new(0)),
        })));
        (p, asked, spare)
    }

    fn later() -> Instant {
        Instant::now().checked_add(Duration::from_secs(5)).unwrap()
    }

    #[test]
    fn the_pool_is_read_once_then_at_most_once_a_second_and_kept_on_no_answer() {
        let (p, asked, silent) = places(Some(Some(b"replicas=1,4=n4,5=n5")));
        let (v, pool) = p.pool();
        assert_eq!(pool.map(|p| p.entries.len()), Some(2));
        assert_eq!(p.name_of(5).as_deref(), Some("n5"));
        assert_eq!(p.name_of(9), None);
        let _ = p.pool();
        assert!(!p.refresh(later()), "read within a second");
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(p.pool().0, v);
        // No answer from group 1: nothing known, and nothing to name.
        assert_eq!(silent.pool(), (0, None));
        assert!(
            !silent.refresh(Instant::now()),
            "a passed deadline asks nothing"
        );
        // Expired: the next use reads again, but not twice in a second.
        p.expire();
        let _ = p.pool();
        assert_eq!(asked.load(Ordering::SeqCst), 1, "within a second");
        p.held.lock().unwrap().at = Instant::now().checked_sub(READ_EVERY);
        let _ = p.pool();
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        let _ = p.pool();
        assert_eq!(asked.load(Ordering::SeqCst), 2, "read, so no longer stale");
    }

    #[test]
    fn a_change_moves_the_version_and_an_unset_pool_is_none() {
        let (p, _, _) = places(Some(None));
        assert_eq!(p.pool(), (0, None));
        let (q, _, _) = places(Some(Some(b"replicas=1,4=n4")));
        assert_eq!(q.pool().0, 1);
        q.held.lock().unwrap().at = None;
        assert!(!q.refresh(later()), "the same pool again");
    }

    #[test]
    fn likely_takes_the_target_then_two_more() {
        let pool = parse(b"replicas=1,1=a,2=b,3=c,4=d,5=e").unwrap();
        let got = Places::likely(&pool, 7);
        assert_eq!(got.len(), 3);
        let first = target(&pool, 7, &BTreeSet::new())[0];
        assert_eq!(got[0].0, first);
    }
}
