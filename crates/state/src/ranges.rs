//! The register seam over many groups (ADR 0906): a root group holds
//! the range map, each range is a group, and a key goes to the range the
//! map names. The map is advisory: a range that does not serve a key says
//! so (`WrongRange`, `Moving`, both definite) and the client reads the map
//! again. A split is driven from here: the child is made from the cuts, the
//! root create of `ranges/<at>` commits it, then the parent shrinks; a
//! tombstone in the same key aborts it. Every step can be repeated, so a
//! driver that stopped is resumed by calling again.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::Duration;

use oss_blob::error::{BlobError, BlobResult};
use oss_blob::register::SwapOutcome;

use crate::command::{Op, Query, Reply};
use crate::range::{RangeOp, RangeState};
use crate::wire::Request;

/// The longest split key: the root map key `ranges/<at>` must stay a valid key.
pub const MAX_SPLIT_AT: usize = 1024 - "ranges/".len();

/// The root group: the range map and nothing else.
pub const ROOT: u64 = 1;
const MAP_PREFIX: &str = "ranges/";
/// Times a request follows a changed map before it gives up.
const ATTEMPTS: usize = 8;
const TOMBSTONE: u64 = 0;

/// How requests reach groups, one `exchange` a request.
pub trait Groups: Send + Sync {
    /// Sends `request` to `group` and returns its answer as it is (a
    /// `WrongRange` or `Moving` included); `None` when none came in time.
    /// It finds the leader and retries what was not proposed, never what
    /// may have been.
    fn exchange(&self, group: u64, request: &Request) -> Option<Reply>;

    /// A random draw for the first generation of a register.
    fn draw(&self) -> Option<u64>;

    /// Makes group `child` of `parent`'s pending split from the cuts of
    /// `parent`'s replicas, and returns whether it is serving: a quorum
    /// holds its cut and it has a leader. Calling it again is harmless.
    fn start_child(&self, parent: u64, child: u64) -> bool;
}

/// How a split ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitOutcome {
    /// The child serves its half and the parent gave it up.
    Committed,
    /// The split was taken back; the parent serves everything again.
    Cancelled,
    /// The child is not serving yet; call again, or abort.
    Waiting,
    /// No split was pending.
    Idle,
}

/// A [`oss_blob::state::StateStore`] over a root group and the range groups it names.
pub struct RangeStore<G> {
    groups: G,
    map: RwLock<BTreeMap<String, u64>>,
    /// Reloads begun; a caller that waited while another began one after it
    /// came in takes that one's map.
    reloaded: AtomicU64,
    reloading: Mutex<()>,
    /// The range to make when the root has no map at all.
    first: Option<u64>,
    /// Planted fault: the parent shrinks before the child is serving.
    shrink_early: bool,
    /// The group that gave each watch token not yet used, by prefix and
    /// token (`None`: two groups gave it): a token is an apply index of its
    /// group, meaningless in any other.
    watching: Mutex<BTreeMap<(String, u64), Option<u64>>>,
}

fn descriptor(id: u64) -> Vec<u8> {
    id.to_le_bytes().to_vec()
}

fn id_of(value: &[u8]) -> Option<u64> {
    Some(u64::from_le_bytes(value.try_into().ok()?))
}

impl<G: Groups> RangeStore<G> {
    /// A store over `groups` with an empty map cache.
    pub fn new(groups: G) -> Self {
        Self {
            groups,
            map: RwLock::new(BTreeMap::new()),
            reloaded: AtomicU64::new(0),
            reloading: Mutex::new(()),
            first: None,
            shrink_early: false,
            watching: Mutex::new(BTreeMap::new()),
        }
    }

    /// Plants the fault of a parent that shrinks before the child serves.
    #[must_use]
    pub fn with_shrink_early(mut self) -> Self {
        self.shrink_early = true;
        self
    }

    /// When the root answers that it has no map, makes group `range` the one
    /// range serving every key (any node may; the root's create decides).
    #[must_use]
    pub fn with_first_range(mut self, range: u64) -> Self {
        self.first = Some(range);
        self
    }

    /// The groups, for a test to reach the simulation.
    pub fn groups(&self) -> &G {
        &self.groups
    }

    fn ask(&self, group: u64, request: &Request) -> BlobResult<Reply> {
        let got = self.groups.exchange(group, request);
        match got {
            Some(Reply::Ambiguous | Reply::Busy | Reply::NotLeader(_)) | None => {
                Err(BlobError::Unavailable)
            }
            Some(Reply::Refused(why)) if why.contains("full") => Err(BlobError::CapacityExceeded),
            Some(Reply::Refused(why)) => Err(BlobError::InvalidArgument(why)),
            Some(reply) => Ok(reply),
        }
    }

    /// Makes `range` the group serving every key: it takes the bounds, then
    /// the map names it. For a store with no ranges yet.
    ///
    /// # Errors
    /// A group did not answer or refused.
    pub fn bootstrap(&self, range: u64) -> BlobResult<()> {
        let init = Request::Op(Op::Range(RangeOp::Init {
            start: String::new(),
            end: None,
        }));
        match self.ask(range, &init) {
            Ok(Reply::Done) | Err(BlobError::InvalidArgument(_)) => {}
            Ok(_) => return Err(BlobError::Unavailable),
            Err(e) => return Err(e),
        }
        // A conflict is a bootstrap already done.
        self.create_root(MAP_PREFIX, range)?;
        self.reload()
    }

    // Whether group `id` still serves up to `end` with no split pending.
    fn bounds_match(&self, id: u64, end: Option<&str>) -> BlobResult<bool> {
        match self.ask(id, &Request::Query(Query::Range))? {
            Reply::Range(state) => Ok(state.end.as_deref() == end && state.pending.is_none()),
            _ => Err(BlobError::Unavailable),
        }
    }

    fn create_root(&self, key: &str, id: u64) -> BlobResult<SwapOutcome> {
        let op = Op::Create {
            key: key.to_owned(),
            value: descriptor(id),
            rand: self.groups.draw().ok_or(BlobError::Unavailable)?,
        };
        match self.ask(ROOT, &Request::Op(op))? {
            Reply::Swap(o) => Ok(o),
            _ => Err(BlobError::Unavailable),
        }
    }

    fn root_value(&self, key: &str) -> BlobResult<Option<u64>> {
        let get = Request::Query(Query::Get {
            key: key.to_owned(),
        });
        match self.ask(ROOT, &get)? {
            Reply::Value(None) => Ok(None),
            Reply::Value(Some((_, v))) => Ok(id_of(&v)),
            _ => Err(BlobError::Unavailable),
        }
    }

    /// Reads the range map again from the root.
    ///
    /// # Errors
    /// The root did not answer.
    pub fn reload(&self) -> BlobResult<()> {
        // One reload at a time: a caller that waited takes the map the one
        // ahead of it read.
        let seen = self.reloaded.load(Ordering::SeqCst);
        // `reloaded` counts reloads begun: one begun after this caller came
        // in, which the lock made finish first, has read what it needs.
        let _one = self
            .reloading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.reloaded.load(Ordering::SeqCst) != seen {
            return Ok(());
        }
        self.reloaded.fetch_add(1, Ordering::SeqCst);
        let fresh = self.read_map()?;
        *self
            .map
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = fresh;
        Ok(())
    }

    // The map as the root holds it now, read page by page.
    fn read_map(&self) -> BlobResult<BTreeMap<String, u64>> {
        let mut fresh = BTreeMap::new();
        let mut after: Option<String> = None;
        loop {
            let page = Request::Query(Query::List {
                prefix: MAP_PREFIX.to_owned(),
                start_after: after.clone(),
                max: 1_000,
            });
            let Reply::Page { keys, truncated } = self.ask(ROOT, &page)? else {
                return Err(BlobError::Unavailable);
            };
            for (key, _) in &keys {
                if let Some(id) = self.root_value(key)?
                    && id != TOMBSTONE
                    && let Some(start) = key.strip_prefix(MAP_PREFIX)
                {
                    fresh.insert(start.to_owned(), id);
                }
            }
            match keys.last() {
                Some((last, _)) if truncated => after = Some(last.clone()),
                _ => break,
            }
        }
        Ok(fresh)
    }

    // The range a key is in: the last start at or before it.
    fn route(&self, key: &str) -> BlobResult<u64> {
        for _ in 0..3 {
            let found = self
                .map
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .range::<str, _>((std::ops::Bound::Unbounded, std::ops::Bound::Included(key)))
                .next_back()
                .map(|(_, id)| *id);
            if let Some(id) = found {
                return Ok(id);
            }
            self.reload()?;
            // The root answered and holds no map: the first range is made,
            // never after a failed reload (that returned above).
            if let Some(first) = self.first
                && self
                    .map
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_empty()
            {
                self.bootstrap(first)?;
            }
        }
        Err(BlobError::Unavailable)
    }

    // A request for the range of `key`, followed across changes of the map.
    fn routed(&self, key: &str, request: &Request) -> BlobResult<Reply> {
        if key.starts_with(MAP_PREFIX) {
            return Err(BlobError::InvalidArgument("a key under the map's prefix"));
        }
        for attempt in 0..ATTEMPTS {
            let id = self.route(key)?;
            match self.ask(id, request)? {
                Reply::Moving { .. } => {
                    // The child is not serving yet: give it time before
                    // asking the root again.
                    let wait = u64::try_from(attempt.saturating_add(1)).unwrap_or(1);
                    std::thread::sleep(Duration::from_millis(wait.saturating_mul(10)));
                    self.reload()?;
                }
                Reply::WrongRange { .. } => self.reload()?,
                other => return Ok(other),
            }
        }
        Err(BlobError::Unavailable)
    }

    /// Whether the root's map names `group`, read fresh.
    ///
    /// # Errors
    /// The root did not answer.
    pub fn map_holds(&self, group: u64) -> BlobResult<bool> {
        Ok(self.map_ids()?.contains(&group))
    }

    /// The groups the root's map names, read fresh (never from the cache,
    /// or from a read another caller's failed).
    ///
    /// # Errors
    /// The root did not answer.
    pub fn map_ids(&self) -> BlobResult<Vec<u64>> {
        Ok(self.read_map()?.into_values().collect())
    }

    /// The range group `group` serves now.
    ///
    /// # Errors
    /// The group did not answer.
    pub fn range_of(&self, group: u64) -> BlobResult<RangeState> {
        match self.ask(group, &Request::Query(Query::Range))? {
            Reply::Range(state) => Ok(*state),
            _ => Err(BlobError::Unavailable),
        }
    }

    /// Starts a split of `parent` at `at` into `child` on `replicas`:
    /// freezes the upper half. A split already pending for `child` counts.
    ///
    /// # Errors
    /// A group did not answer, or the entry was refused.
    pub fn begin_split(
        &self,
        parent: u64,
        at: &str,
        child: u64,
        replicas: Vec<u64>,
    ) -> BlobResult<()> {
        if at.len() > MAX_SPLIT_AT {
            return Err(BlobError::InvalidArgument("split key too long"));
        }
        let op = Request::Op(Op::Range(RangeOp::Split {
            at: at.to_owned(),
            child,
            replicas,
        }));
        match self.ask(parent, &op) {
            Ok(Reply::Done) => Ok(()),
            Err(BlobError::InvalidArgument(_)) => {
                let state = self.range_of(parent)?;
                if state
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.child == child && p.at == at)
                {
                    Ok(())
                } else {
                    Err(BlobError::InvalidArgument("the split was refused"))
                }
            }
            Ok(_) => Err(BlobError::Unavailable),
            Err(e) => Err(e),
        }
    }

    /// Drives `parent`'s pending split as far as it goes; repeating it
    /// after a stop resumes from what the groups and the root hold.
    ///
    /// # Errors
    /// A group did not answer.
    pub fn finish_split(&self, parent: u64) -> BlobResult<SplitOutcome> {
        let state = self.range_of(parent)?;
        let Some(p) = state.pending else {
            return Ok(SplitOutcome::Idle);
        };
        let key = format!("{MAP_PREFIX}{}", p.at);
        if self.shrink_early {
            self.shrink(parent, p.child)?;
            return Ok(SplitOutcome::Committed);
        }
        match self.root_value(&key)? {
            Some(TOMBSTONE) => self.cancel(parent, p.child),
            Some(id) if id == p.child => self.shrink_and_reload(parent, p.child),
            Some(_) => Err(BlobError::InvalidArgument(
                "another range holds the split key",
            )),
            None => {
                if !self.groups.start_child(parent, p.child) {
                    return Ok(SplitOutcome::Waiting);
                }
                match self.create_root(&key, p.child)? {
                    SwapOutcome::Applied(_) => self.shrink_and_reload(parent, p.child),
                    // Another driver, or an abort, got there first: read it.
                    SwapOutcome::Conflict(_) => self.finish_split(parent),
                }
            }
        }
    }

    /// Takes a pending split back if the child never served: a tombstone in
    /// the split's map key (which makes the create impossible), then the
    /// freeze is lifted. If the create won, the split is finished instead.
    ///
    /// # Errors
    /// A group did not answer.
    pub fn abort_split(&self, parent: u64) -> BlobResult<SplitOutcome> {
        let state = self.range_of(parent)?;
        let Some(p) = state.pending else {
            return Ok(SplitOutcome::Idle);
        };
        let key = format!("{MAP_PREFIX}{}", p.at);
        match self.create_root(&key, TOMBSTONE)? {
            SwapOutcome::Applied(_) => {
                let out = self.cancel(parent, p.child)?;
                self.clear_tombstone(&key);
                Ok(out)
            }
            SwapOutcome::Conflict(_) => self.finish_split(parent),
        }
    }

    // Removes a cancelled split's tombstone so the same key can be split
    // again; a failure leaves it, and a later split there is cancelled.
    fn clear_tombstone(&self, key: &str) {
        let get = Request::Query(Query::Get {
            key: key.to_owned(),
        });
        if let Ok(Reply::Value(Some((generation, v)))) = self.ask(ROOT, &get)
            && id_of(&v) == Some(TOMBSTONE)
        {
            let del = Op::Delete {
                key: key.to_owned(),
                expected: generation,
            };
            let _ = self.ask(ROOT, &Request::Op(del));
        }
    }

    fn cancel(&self, parent: u64, child: u64) -> BlobResult<SplitOutcome> {
        let op = Request::Op(Op::Range(RangeOp::CancelSplit { child }));
        match self.ask(parent, &op) {
            Ok(Reply::Done) | Err(BlobError::InvalidArgument(_)) => Ok(SplitOutcome::Cancelled),
            Ok(_) => Err(BlobError::Unavailable),
            Err(e) => Err(e),
        }
    }

    fn shrink(&self, parent: u64, child: u64) -> BlobResult<()> {
        let op = Request::Op(Op::Range(RangeOp::Shrink { child }));
        match self.ask(parent, &op)? {
            Reply::Done => Ok(()),
            _ => Err(BlobError::Unavailable),
        }
    }

    fn shrink_and_reload(&self, parent: u64, child: u64) -> BlobResult<SplitOutcome> {
        self.shrink(parent, child)?;
        self.reload()?;
        Ok(SplitOutcome::Committed)
    }
}

mod store;
mod values;
