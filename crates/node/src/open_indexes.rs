//! The indexes a reader keeps open, the order they were last searched in,
//! and the first opens under way, so one index is opened by one search at a
//! time and the least recently searched is closed first
//! ([ADR 0014](../../../docs/adr/0014-open-indexes-pool.md)).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

/// One first open under way, which other searches of the index wait for.
#[derive(Debug, Default)]
pub struct Opening {
    done: Mutex<bool>,
    finished: Condvar,
}

impl Opening {
    /// Waits until the open finishes, opened or failed.
    pub fn wait(&self) {
        // Waiting out another request's cold open is a cold open's wait.
        let _waiting = oss_blob::cost::timed(oss_blob::cost::Part::Open);
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        while !*done {
            done = self
                .finished
                .wait(done)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn finish(&self) {
        *self.done.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.finished.notify_all();
    }
}

/// What a search of an index finds.
pub enum Found<T> {
    /// The index is open; it is now the most recently searched.
    Open(Arc<T>),
    /// Another search is opening it: wait, then look again.
    Wait(Arc<Opening>),
    /// Nobody is: this search opens it, and calls [`OpenSet::finish`]
    /// when done, whatever the outcome.
    Lead,
}

/// The open indexes, each a `T`.
#[derive(Debug)]
pub struct OpenSet<T> {
    /// Each open index and the tick of its last search.
    indexes: HashMap<Arc<str>, (Arc<T>, u64)>,
    /// Each open index by the tick of its last search, oldest first.
    by_use: BTreeMap<u64, Arc<str>>,
    /// The first opens under way, at most one a search in flight.
    opening: HashMap<Arc<str>, Arc<Opening>>,
    /// The next tick.
    tick: u64,
    /// Counts each index added to or taken out of the set.
    generation: u64,
}

impl<T> Default for OpenSet<T> {
    fn default() -> Self {
        Self {
            // ALLOC: one entry an open index; the open_indexes pool bounds them.
            indexes: HashMap::new(),
            // ALLOC: one entry an open index, as above.
            by_use: BTreeMap::new(),
            // ALLOC: one entry a search in flight, at most the server's workers.
            opening: HashMap::new(),
            tick: 0,
            generation: 0,
        }
    }
}

impl<T> OpenSet<T> {
    /// The open indexes, in no order.
    pub fn values(&self) -> impl Iterator<Item = &Arc<T>> {
        self.indexes.values().map(|(held, _)| held)
    }

    /// Changes whenever an index is added to the set or taken out of it, so
    /// a caller can tell the open indexes are the ones it last saw without
    /// looking at them.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// How many indexes are open.
    pub fn len(&self) -> usize {
        self.indexes.len()
    }

    /// Whether no index is open.
    pub fn is_empty(&self) -> bool {
        self.indexes.is_empty()
    }

    /// What a search of `index` finds; a [`Found::Lead`] marks the index as
    /// being opened.
    pub fn find(&mut self, index: &str) -> Found<T> {
        if let Some(held) = self.touch(index) {
            return Found::Open(held);
        }
        if let Some(opening) = self.opening.get(index) {
            return Found::Wait(Arc::clone(opening));
        }
        // ALLOC: the index name, once a first open; at most one a search in flight.
        self.opening.insert(Arc::from(index), Arc::default());
        Found::Lead
    }

    /// Ends the first open of `index` this search leads, adding `held` as
    /// the most recently searched when it opened, and wakes the searches
    /// waiting for it.
    pub fn finish(&mut self, index: &str, held: Option<Arc<T>>) {
        if let Some(held) = held {
            let tick = self.next_tick();
            let name = self
                .opening
                .get_key_value(index)
                .map(|(name, _)| Arc::clone(name))
                // ALLOC: the index name, once an open index.
                .unwrap_or_else(|| Arc::from(index));
            self.by_use.insert(tick, Arc::clone(&name));
            self.changed();
            if let Some((_, old)) = self.indexes.insert(name, (held, tick)) {
                self.by_use.remove(&old);
            }
        }
        if let Some(opening) = self.opening.remove(index) {
            opening.finish();
        }
    }

    /// Whether a first open of `index` is under way.
    pub fn is_opening(&self, index: &str) -> bool {
        self.opening.contains_key(index)
    }

    /// The total `size` of the open indexes no search holds: what closing
    /// every one of them would free.
    pub fn idle_bytes(&self, size: impl Fn(&T) -> usize) -> usize {
        self.indexes
            .values()
            .filter(|(held, _)| Arc::strong_count(held) == 1)
            .map(|(held, _)| size(held))
            .fold(0usize, usize::saturating_add)
    }

    /// Closes the least recently searched index that no search holds, and
    /// hands it back for the caller to drop once the set's lock is
    /// released; `None` when every open index is held or none is open.
    /// Closing a held index would free nothing until its searches end, and
    /// cost its next search a cold open.
    pub fn close_oldest(&mut self) -> Option<Arc<T>> {
        let idle = self.by_use.iter().find_map(|(tick, name)| {
            self.indexes
                .get(name)
                .filter(|(held, _)| Arc::strong_count(held) == 1)
                .map(|_| *tick)
        });
        let name = self.by_use.remove(&idle?)?;
        self.changed();
        self.indexes.remove(&name).map(|(held, _)| held)
    }

    /// Takes every open index whose name starts with `prefix` out of the
    /// set, held by searches or not, and hands them back for the caller to
    /// drop once the set's lock is released. Opens in flight are untouched.
    pub fn release_prefix(&mut self, prefix: &str) -> Vec<Arc<T>> {
        let names: Vec<Arc<str>> = self
            .indexes
            .keys()
            .filter(|name| name.starts_with(prefix))
            .cloned()
            .collect();
        names
            .iter()
            .filter_map(|name| {
                let (held, tick) = self.indexes.remove(name)?;
                self.by_use.remove(&tick);
                self.generation = self.generation.wrapping_add(1);
                Some(held)
            })
            .collect()
    }

    /// The open `index`, without counting as a search of it.
    pub fn peek(&self, index: &str) -> Option<&Arc<T>> {
        self.indexes.get(index).map(|(held, _)| held)
    }

    /// Takes `index` out of the set, held by searches or not, and hands it
    /// back for the caller to drop once the set's lock is released. A search
    /// that holds it finishes on it; the next search opens afresh.
    pub fn release(&mut self, index: &str) -> Option<Arc<T>> {
        let (name, (held, tick)) = self.indexes.remove_entry(index)?;
        self.by_use.remove(&tick);
        self.changed();
        let _ = name;
        Some(held)
    }

    /// `index`, now the most recently searched, if it is open.
    fn touch(&mut self, index: &str) -> Option<Arc<T>> {
        let tick = self.next_tick();
        let (held, used) = self.indexes.get_mut(index)?;
        let held = Arc::clone(held);
        let old = std::mem::replace(used, tick);
        if let Some(name) = self.by_use.remove(&old) {
            self.by_use.insert(tick, name);
        }
        Some(held)
    }

    fn changed(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    fn next_tick(&mut self) -> u64 {
        let tick = self.tick;
        self.tick = tick.saturating_add(1);
        tick
    }
}

/// Whether an opened index is still current as its open ends.
type Current<'a, T> = Box<dyn Fn(&T) -> bool + 'a>;

/// Ends a first open when dropped, so a search that fails or panics while
/// opening never leaves the others waiting.
pub struct Lead<'a, T> {
    set: &'a Mutex<OpenSet<T>>,
    index: &'a str,
    held: Option<Arc<T>>,
    /// Whether the opened index is still current, asked under the set's
    /// lock as the open ends.
    current: Option<Current<'a, T>>,
}

impl<'a, T> Lead<'a, T> {
    /// The first open of `index` in `set`, which this search leads.
    pub fn new(set: &'a Mutex<OpenSet<T>>, index: &'a str) -> Self {
        Self {
            set,
            index,
            held: None,
            current: None,
        }
    }

    /// Records the opened index, added to the set when this ends.
    pub fn opened(mut self, held: Arc<T>) -> Arc<T> {
        self.held = Some(Arc::clone(&held));
        held
    }

    /// As [`Lead::opened`], kept only if `current` says so as the open ends:
    /// under the set's lock, so nothing that would make it stale can land
    /// between the answer and the keep. Either way `held` serves the search
    /// that opened it.
    pub fn opened_if(mut self, held: Arc<T>, current: impl Fn(&T) -> bool + 'a) -> Arc<T> {
        self.current = Some(Box::new(current));
        self.held = Some(Arc::clone(&held));
        held
    }
}

impl<T> Drop for Lead<'_, T> {
    fn drop(&mut self) {
        let mut set = lock(self.set);
        let current = self.current.take();
        let held = self
            .held
            .take()
            .filter(|held| current.as_ref().is_none_or(|current| current(held)));
        set.finish(self.index, held);
    }
}

/// Locks `set`, taking it over if a search panicked holding it: every
/// change to it is one whole step.
pub fn lock<T>(set: &Mutex<OpenSet<T>>) -> MutexGuard<'_, OpenSet<T>> {
    set.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_no_longer_current_as_it_ends_is_not_kept() {
        let set: Mutex<OpenSet<u8>> = Mutex::default();
        assert!(!lock(&set).is_opening("a"));
        assert!(matches!(lock(&set).find("a"), Found::Lead));
        assert!(lock(&set).is_opening("a"));
        let served = Lead::new(&set, "a").opened_if(Arc::new(1), |v| *v > 1);
        assert_eq!(*served, 1, "it serves its own search");
        assert!(lock(&set).peek("a").is_none(), "the stale open is not kept");
        assert!(!lock(&set).is_opening("a"));
        assert!(matches!(lock(&set).find("a"), Found::Lead));
        drop(Lead::new(&set, "a").opened_if(Arc::new(2), |v| *v > 1));
        assert!(matches!(lock(&set).find("a"), Found::Open(v) if *v == 2));
    }

    #[test]
    fn the_least_recently_found_closes_first() {
        let mut set: OpenSet<u8> = OpenSet::default();
        assert!(set.is_empty());
        for (i, name) in ["a", "b"].into_iter().enumerate() {
            assert!(matches!(set.find(name), Found::Lead));
            set.finish(name, Some(Arc::new(u8::try_from(i).expect("small"))));
        }
        assert!(!set.is_empty());
        assert!(matches!(set.find("a"), Found::Open(v) if *v == 0));
        assert!(set.close_oldest().is_some());
        assert_eq!(set.len(), 1);
        assert!(matches!(set.find("b"), Found::Lead), "b was closed");
        set.finish("b", None);
        assert!(matches!(set.find("a"), Found::Open(_)));
        assert!(set.close_oldest().is_some());
        assert!(set.close_oldest().is_none());
    }

    #[test]
    fn an_index_a_search_holds_is_not_closed() {
        let mut set: OpenSet<u8> = OpenSet::default();
        for name in ["a", "b"] {
            assert!(matches!(set.find(name), Found::Lead));
            set.finish(name, Some(Arc::new(0)));
        }
        let Found::Open(held) = set.find("a") else {
            panic!("a is open");
        };
        let Found::Open(_) = set.find("b") else {
            panic!("b is open");
        };
        assert_eq!(set.idle_bytes(|_| 10), 10, "only b is idle");
        // a is the oldest, but held: b closes instead.
        assert!(set.close_oldest().is_some());
        assert!(matches!(set.find("b"), Found::Lead), "b was closed");
        set.finish("b", None);
        assert!(set.close_oldest().is_none(), "only the held a is left");
        assert_eq!(set.len(), 1);
        drop(held);
        assert!(set.close_oldest().is_some());
        assert!(set.is_empty());
    }

    #[test]
    fn a_second_search_waits_for_the_first_open() {
        let set: Arc<Mutex<OpenSet<u8>>> = Arc::default();
        assert!(matches!(lock(&set).find("a"), Found::Lead));
        let Found::Wait(opening) = lock(&set).find("a") else {
            panic!("not waiting");
        };
        let lead = Lead::new(&set, "a");
        let (woken, ended) = std::sync::mpsc::sync_channel(1);
        let waiter = std::thread::spawn(move || {
            opening.wait();
            woken.send(()).expect("sends");
        });
        assert!(
            ended
                .recv_timeout(std::time::Duration::from_millis(100))
                .is_err(),
            "the waiter waits until the open ends"
        );
        assert_eq!(*lead.opened(Arc::new(7)), 7);
        ended.recv().expect("woken");
        waiter.join().expect("joins");
        assert!(matches!(lock(&set).find("a"), Found::Open(v) if *v == 7));
    }

    #[test]
    fn a_failed_open_lets_the_next_search_lead() {
        let set: Mutex<OpenSet<u8>> = Mutex::default();
        assert!(matches!(lock(&set).find("a"), Found::Lead));
        drop(Lead::new(&set, "a"));
        assert!(matches!(lock(&set).find("a"), Found::Lead));
        assert!(lock(&set).is_empty());
    }

    #[test]
    fn a_released_index_is_peeked_no_more_and_opens_afresh() {
        let mut set: OpenSet<u8> = OpenSet::default();
        assert!(set.peek("a").is_none());
        assert!(set.release("a").is_none());
        assert!(matches!(set.find("a"), Found::Lead));
        set.finish("a", Some(Arc::new(4)));
        assert_eq!(set.peek("a").map(|h| **h), Some(4));
        // A search holds it; releasing still takes it out of the set.
        let Found::Open(held) = set.find("a") else {
            panic!("a is open");
        };
        let released = set.release("a").expect("released");
        assert!(Arc::ptr_eq(&held, &released));
        assert!(set.peek("a").is_none());
        assert!(set.is_empty());
        assert!(set.close_oldest().is_none(), "nothing left to close");
        assert!(
            matches!(set.find("a"), Found::Lead),
            "the next search opens"
        );
    }

    #[test]
    fn releasing_a_prefix_takes_every_index_under_it_and_no_other() {
        let mut set: OpenSet<u8> = OpenSet::default();
        for (name, v) in [("pit:x#0", 1), ("pit:x#1", 2), ("pit:xy#0", 3), ("a", 4)] {
            assert!(matches!(set.find(name), Found::Lead));
            set.finish(name, Some(Arc::new(v)));
        }
        let mut taken: Vec<u8> = set.release_prefix("pit:x#").iter().map(|h| **h).collect();
        taken.sort_unstable();
        assert_eq!(taken, vec![1, 2]);
        assert_eq!(set.len(), 2);
        assert!(set.peek("pit:xy#0").is_some() && set.peek("a").is_some());
        assert!(set.release_prefix("pit:x#").is_empty());
        // The use order forgot them: closing the oldest takes what is left.
        assert_eq!(set.close_oldest().map(|h| *h), Some(3));
    }

    #[test]
    fn peeking_does_not_count_as_a_search() {
        let mut set: OpenSet<u8> = OpenSet::default();
        for (i, name) in ["a", "b"].into_iter().enumerate() {
            assert!(matches!(set.find(name), Found::Lead));
            set.finish(name, Some(Arc::new(u8::try_from(i).expect("small"))));
        }
        // a is the oldest; peeking at it leaves it the oldest.
        assert!(set.peek("a").is_some());
        let oldest = set.close_oldest().expect("one closes");
        assert_eq!(*oldest, 0);
    }

    #[test]
    fn the_generation_changes_when_an_index_comes_or_goes_and_not_on_a_search() {
        let mut set: OpenSet<u8> = OpenSet::default();
        let mut seen = set.generation();
        let mut changed = |set: &OpenSet<u8>| {
            let now = set.generation();
            std::mem::replace(&mut seen, now) != now
        };
        assert!(matches!(set.find("a"), Found::Lead));
        set.finish("a", Some(Arc::new(1)));
        assert!(changed(&set), "opened");
        assert!(matches!(set.find("a"), Found::Open(_)));
        assert!(set.peek("a").is_some());
        assert!(!changed(&set), "searched");
        assert!(matches!(set.find("b"), Found::Lead));
        set.finish("b", None);
        assert!(!changed(&set), "an open that failed");
        assert!(set.release("a").is_some());
        assert!(changed(&set), "released");
        for name in ["c", "d"] {
            assert!(matches!(set.find(name), Found::Lead));
            set.finish(name, Some(Arc::new(1)));
        }
        changed(&set);
        assert!(set.close_oldest().is_some());
        assert!(changed(&set), "closed");
        assert_eq!(set.release_prefix("d").len(), 1);
        assert!(changed(&set), "released by prefix");
        assert!(set.release_prefix("z").is_empty());
        assert!(!changed(&set));
    }
}
