//! Watches the driver holds: a `Watch` whose first page came back empty
//! waits here, by prefix, until a change lands under its prefix, its hold
//! runs out, or the replica stops leading. Every answer is read from what
//! the replica applied, which already covers the read barrier the first
//! page passed, so a later answer is never older than the first.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_state::raft::Raft;
use oss_state::wire::Request;
use oss_state::{MAX_WATCH_HOLD_MS, Query, Reply, Role};

use super::slot::Slot;

/// Watches one group holds at most; past it a watch is answered at once.
pub(super) const MAX_WAITERS: usize = 4_096;

/// Bytes the held watches take at most, prefixes and fixed parts.
pub(super) const MAX_WAITER_BYTES: usize = 4 << 20;

// What a held watch takes besides its prefix: its slot, the deferred
// answer and its entry, rounded up.
const FIXED: usize = 512;

// What a watch asked to be held for, while its first page is read.
struct Hold {
    prefix: String,
    max: usize,
    hold: Duration,
}

struct Waiter {
    after: u64,
    max: usize,
    deadline: Instant,
    slot: Arc<Slot>,
}

/// The held watches of one driver.
#[derive(Default)]
pub(super) struct Waiters {
    // Watches whose first page is still being read, by request number.
    asked: HashMap<u64, Hold>,
    held: BTreeMap<String, Vec<Waiter>>,
    count: usize,
    bytes: usize,
    // The apply index the held watches were last looked at.
    seen: u64,
    // The served range's epoch and pending split when last looked at.
    mark: Option<(u64, Option<u64>)>,
    // Pages read again for held watches, for tests of what a batch costs.
    rereads: u64,
}

impl Waiters {
    /// Notes request `req` when it is a watch that may be held.
    pub(super) fn asked(&mut self, req: u64, request: &Request) {
        if let Request::Query(Query::Watch {
            after: Some(_),
            prefix,
            max,
            hold_ms,
        }) = request
            && *hold_ms > 0
        {
            self.asked.insert(
                req,
                Hold {
                    prefix: prefix.clone(),
                    max: *max,
                    hold: Duration::from_millis((*hold_ms).min(MAX_WATCH_HOLD_MS)),
                },
            );
        }
    }

    /// Request `req` was never answered: it is no longer asked.
    pub(super) fn forget(&mut self, req: u64) {
        self.asked.remove(&req);
    }

    /// The replica answered request `req`, whose caller waits until
    /// `deadline`: an empty page of a watch that may be held is held, within
    /// the bounds; anything else goes to the caller.
    pub(super) fn answer(
        &mut self,
        req: u64,
        reply: Reply,
        slot: Arc<Slot>,
        deadline: Instant,
        now: Instant,
    ) {
        let Some(hold) = self.asked.remove(&req) else {
            slot.put(reply);
            return;
        };
        let add = hold.prefix.len().saturating_add(FIXED);
        let token = match &reply {
            Reply::Watched {
                events,
                token,
                more: false,
            } if events.is_empty() => Some(*token),
            _ => None,
        };
        let room = self.count < MAX_WAITERS && self.bytes.saturating_add(add) <= MAX_WAITER_BYTES;
        let Some(after) = token.filter(|_| room) else {
            slot.put(reply);
            return;
        };
        self.count = self.count.saturating_add(1);
        self.bytes = self.bytes.saturating_add(add);
        self.held.entry(hold.prefix).or_default().push(Waiter {
            after,
            max: hold.max,
            deadline: deadline.min(now.checked_add(hold.hold).unwrap_or(now)),
            slot,
        });
    }

    /// Looks at the held watches after a batch: reads again those a change
    /// landed under (all of them when the changes are no longer kept or the
    /// served range moved), answers each whose page is no longer empty, and
    /// answers those whose hold ran out, and all of them when the replica no
    /// longer leads.
    pub(super) fn serve(&mut self, raft: &Raft, now: Instant) {
        let applied = raft.applied_index();
        let range = raft.kv().range();
        let mark = (range.epoch, range.pending.as_ref().map(|p| p.child));
        let moved = self.mark.replace(mark).is_some_and(|m| m != mark);
        if self.count == 0 {
            self.seen = applied;
            return;
        }
        let leads = raft.role() == Role::Leader;
        // The held prefixes a change landed under: each prefix of each
        // changed key, looked up.
        let mut touched: BTreeSet<String> = BTreeSet::new();
        let mut every = moved;
        if applied != self.seen && !every {
            let held = &self.held;
            every = !raft.changed_since(self.seen, &mut |key| {
                for (i, _) in key.char_indices().chain([(key.len(), ' ')]) {
                    let part = &key[..i];
                    if held.contains_key(part) && !touched.contains(part) {
                        // ALLOC: one held prefix a batch touched, at most one
                        // per held prefix.
                        touched.insert(part.to_owned());
                    }
                }
            });
        }
        self.seen = applied;
        let mut gone = 0_usize;
        let mut freed = 0_usize;
        for (prefix, list) in &mut self.held {
            let read = every || touched.contains(prefix);
            if leads && !read && list.iter().all(|w| w.deadline > now) {
                continue;
            }
            for w in std::mem::take(list) {
                let open = leads && w.deadline > now;
                if open && !read {
                    list.push(w);
                    continue;
                }
                self.rereads = self.rereads.saturating_add(1);
                let reply = raft.watched(w.after, prefix, w.max);
                let empty = matches!(
                    &reply,
                    Reply::Watched { events, more: false, .. } if events.is_empty()
                );
                if open && empty {
                    list.push(w);
                    continue;
                }
                gone = gone.saturating_add(1);
                freed = freed.saturating_add(prefix.len().saturating_add(FIXED));
                w.slot.put(reply);
            }
        }
        self.held.retain(|_, list| !list.is_empty());
        self.count = self.count.saturating_sub(gone);
        self.bytes = self.bytes.saturating_sub(freed);
    }

    /// How long the driver may sleep: `wait`, or less when a held watch's
    /// hold runs out first.
    pub(super) fn cap(&self, wait: Duration, now: Instant) -> Duration {
        self.held
            .values()
            .flatten()
            .map(|w| w.deadline.saturating_duration_since(now))
            .fold(wait, Duration::min)
    }

    /// Watches held now.
    pub(super) const fn count(&self) -> usize {
        self.count
    }

    /// Pages read again for held watches since the start.
    #[cfg(test)]
    pub(super) const fn rereads(&self) -> u64 {
        self.rereads
    }

    /// The driver is leaving: every held watch is told to ask again.
    pub(super) fn close(&mut self) {
        for w in std::mem::take(&mut self.held).into_values().flatten() {
            w.slot.put(Reply::Busy);
        }
        self.count = 0;
        self.bytes = 0;
        self.asked.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn ask(prefix: &str) -> Request {
        Request::Query(Query::Watch {
            after: Some(1),
            prefix: prefix.to_owned(),
            max: 10,
            hold_ms: 5_000,
        })
    }

    fn empty() -> Reply {
        Reply::Watched {
            events: Vec::new(),
            token: 3,
            more: false,
        }
    }

    // A slot that counts the answers it is given.
    fn counted(n: &Arc<AtomicUsize>) -> Arc<Slot> {
        let n = Arc::clone(n);
        Arc::new(Slot::handing(Box::new(move |_| {
            n.fetch_add(1, Ordering::SeqCst);
        })))
    }

    #[test]
    fn only_an_empty_whole_page_of_a_held_watch_waits_within_the_count_bound() {
        let now = Instant::now();
        let later = now.checked_add(Duration::from_secs(9)).unwrap();
        let answered = Arc::new(AtomicUsize::new(0));
        let mut w = Waiters::default();
        for req in 0..MAX_WAITERS as u64 {
            w.asked(req, &ask("p/"));
            w.answer(req, empty(), counted(&answered), later, now);
        }
        assert_eq!(w.count(), MAX_WAITERS);
        assert_eq!(answered.load(Ordering::SeqCst), 0);
        // One past the bound is answered at once.
        let over = MAX_WAITERS as u64;
        w.asked(over, &ask("p/"));
        w.answer(over, empty(), counted(&answered), later, now);
        assert_eq!(answered.load(Ordering::SeqCst), 1);
        let mut fresh = Waiters::default();
        // A cut page, a page with changes, a watch with no hold, and any
        // other call are answered at once.
        let cut = Reply::Watched {
            events: Vec::new(),
            token: 3,
            more: true,
        };
        fresh.asked(1, &ask("p/"));
        fresh.answer(1, cut, counted(&answered), later, now);
        let no_hold = Request::Query(Query::Watch {
            after: Some(1),
            prefix: "p/".to_owned(),
            max: 10,
            hold_ms: 0,
        });
        fresh.asked(2, &no_hold);
        fresh.answer(2, empty(), counted(&answered), later, now);
        fresh.answer(3, empty(), counted(&answered), later, now);
        // A forgotten watch is not held when an answer comes after all.
        fresh.asked(4, &ask("p/"));
        fresh.forget(4);
        fresh.answer(4, empty(), counted(&answered), later, now);
        assert_eq!(answered.load(Ordering::SeqCst), 5);
        assert_eq!(fresh.count(), 0);
    }

    #[test]
    fn the_byte_bound_answers_at_once_and_close_tells_every_held_watch() {
        let now = Instant::now();
        let later = now.checked_add(Duration::from_secs(9)).unwrap();
        let big = "k".repeat(MAX_WAITER_BYTES / 4);
        let replies = Arc::new(Mutex::new(Vec::new()));
        let slot = || {
            let r = Arc::clone(&replies);
            Arc::new(Slot::handing(Box::new(move |reply| {
                r.lock().unwrap().push(reply);
            })))
        };
        let mut w = Waiters::default();
        for req in 0..4 {
            w.asked(req, &ask(&big));
            w.answer(req, empty(), slot(), later, now);
        }
        assert_eq!(w.count(), 3, "the fourth prefix passes the bytes");
        assert_eq!(replies.lock().unwrap().len(), 1);
        // The hold, not the caller's wait, ends a watch, whichever is first.
        assert!(w.cap(Duration::from_secs(60), now) <= Duration::from_secs(5));
        w.close();
        assert_eq!(w.count(), 0);
        let got = replies.lock().unwrap();
        assert_eq!(got.len(), 4);
        assert!(got[1..].iter().all(|r| *r == Reply::Busy));
    }

    // A single replica that leads, its range set to `start..` when given.
    fn leader(start: Option<&str>) -> Raft {
        use oss_state::{Config, HardState, Raft};
        let mut r = Raft::new(
            0,
            vec![0],
            Config::default(),
            HardState::default(),
            Vec::new(),
        );
        for _ in 0..40 {
            step(&mut r, oss_state::Input::Tick);
        }
        if let Some(start) = start {
            let op = oss_state::Op::Range(oss_state::range::RangeOp::Init {
                start: start.to_owned(),
                end: None,
            });
            step(&mut r, oss_state::Input::Propose { req: 900, op });
        }
        r
    }

    fn step(r: &mut Raft, input: oss_state::Input) {
        let mut next = Some(input);
        while let Some(i) = next.take() {
            for a in r.step(i) {
                if let oss_state::Action::Persist(p) = a {
                    next = Some(oss_state::Input::Synced { seq: p.seq });
                }
            }
        }
    }

    fn put(r: &mut Raft, req: u64, key: &str) {
        let op = oss_state::Op::Create {
            key: key.to_owned(),
            value: b"v".to_vec(),
            rand: req,
        };
        step(r, oss_state::Input::Propose { req, op });
    }

    #[test]
    fn a_batch_reads_again_only_the_watches_its_changes_fall_under_in_a_split_group() {
        let mut raft = leader(Some("b/"));
        assert_eq!(raft.role(), Role::Leader);
        let now = Instant::now();
        let later = now.checked_add(Duration::from_secs(9)).unwrap();
        let answered = Arc::new(AtomicUsize::new(0));
        let mut w = Waiters::default();
        let token = raft.applied_index();
        let held = Reply::Watched {
            events: Vec::new(),
            token,
            more: false,
        };
        for req in 0..3 {
            w.asked(req, &ask("b/w/"));
            w.answer(req, held.clone(), counted(&answered), later, now);
        }
        w.serve(&raft, now);
        put(&mut raft, 1, "b/x/1");
        put(&mut raft, 2, "b/w");
        w.serve(&raft, now);
        assert_eq!(w.rereads(), 0, "no change under b/w/");
        assert_eq!(w.count(), 3);
        put(&mut raft, 3, "b/w/1");
        w.serve(&raft, now);
        assert_eq!(w.rereads(), 3);
        assert_eq!(w.count(), 0);
        assert_eq!(answered.load(Ordering::SeqCst), 3);
    }
}
