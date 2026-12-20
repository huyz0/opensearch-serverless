//! The orphan sweep over the registers a register store other than the
//! object store holds (a `group` shards cluster): commit registers and shard
//! heads of an index incarnation that is gone. The container sweep lists
//! only the bucket, which holds neither there.
//!
//! One [`GroupSweeper::slice`] walks the next `budget` keys after its own
//! cursor, commit registers first and heads after, reads the descriptors of
//! their indices, the pins when a register is a candidate, claims the page
//! with one conditional swap of the cursor, and only then removes each
//! candidate at the generation it read: a register or head written since is
//! left for the next cycle. Nothing here reaches the object store but the
//! pins' own reads.

use std::collections::BTreeMap;
use std::sync::Mutex;

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::state::StateStore;
use oss_blob::{MAX_LIST_KEYS, SwapOutcome};
use oss_format::{MANIFEST, MAX_SHARD_HEAD_BYTES, ShardHead};
use oss_meta::{DescriptorStore, validate_index_or_alias};

use super::{Config, IndexPins, PinSource, SKIP_AFTER, name};
use crate::JanitorError;

/// The group walk's cursor, under the base, in the register store: the last
/// key walked, relative to the base, empty meaning start over.
pub const REGISTER_CURSOR: &str = "gc/orphan-register-cursor";

/// Where commit registers are, under the base.
const SEGMENTS: &str = "segments/";
/// Where heads are, under the base.
const HEADS: &str = oss_cluster::heads::HEADS_PREFIX;
/// Index templates kept under the heads' prefix.
const TEMPLATES: &str = "shards/templates/";
/// A cursor is a key; one longer than this is not one.
const CURSOR_BYTES: usize = 1024;

/// What one group slice did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupSlice {
    /// The keys the page listed.
    pub keys: usize,
    /// Keys that are no commit register or head this system wrote, a head
    /// naming no incarnation, or one of a bucket: left alone.
    pub left_unparsed: usize,
    /// Commit registers of an incarnation that is gone.
    pub registers: usize,
    /// Those a pin names: left alone.
    pub pinned: usize,
    /// Heads naming an incarnation that is gone.
    pub heads: usize,
    /// Those still owned, or expired within the grace: left alone.
    pub held: usize,
    /// Registers and heads removed, or counted under dry run.
    pub removed: usize,
    /// Removals lost to a write since the read: left for the next cycle.
    pub moved: usize,
    /// The slice lost its swap of the cursor and stopped.
    pub lost_swap: bool,
    /// The slice reached the end of the keys and wrote the empty cursor.
    pub cycle_ended: bool,
    /// The slice failed too often on one page and claimed it unjudged.
    pub skipped: bool,
}

/// One page of keys and where it ends.
struct Page {
    keys: Vec<String>,
    last: Option<String>,
    more: bool,
}

/// What a key of the page is.
enum Kind<'k> {
    Register(name::Container<'k>),
    Head(ShardHead),
}

impl Kind<'_> {
    /// The index and incarnation the key names.
    fn incarnation(&self) -> (&str, &str) {
        match self {
            Self::Register(c) => (c.index, c.uuid),
            Self::Head(h) => (
                h.index.as_str(),
                h.index_uuid.as_deref().unwrap_or_default(),
            ),
        }
    }
}

/// A key to remove, its generation, and for a register the incarnation
/// a pin may hold.
type Candidate<'k> = (&'k str, u64, Option<(&'k str, &'k str)>);

/// The walk over one deployment's `base` in `state`.
pub struct GroupSweeper<'a> {
    state: &'a dyn StateStore,
    descriptors: &'a DescriptorStore,
    base: String,
    config: Config,
    point_in_time: &'a dyn PinSource,
    snapshots: &'a dyn PinSource,
    head_grace_millis: i64,
    failing: Mutex<(Option<String>, u32)>,
}

impl<'a> GroupSweeper<'a> {
    /// A walk of the registers `state` holds under `base` (empty, or ending
    /// in `/`). A head owned by an expired writer is taken only
    /// `head_grace_millis` after its expiry.
    pub fn new(
        (state, descriptors): (&'a dyn StateStore, &'a DescriptorStore),
        base: &str,
        config: Config,
        (point_in_time, snapshots): (&'a dyn PinSource, &'a dyn PinSource),
        head_grace_millis: i64,
    ) -> Self {
        Self {
            state,
            descriptors,
            // ALLOC: the base, once a sweeper.
            base: base.to_owned(),
            config,
            point_in_time,
            snapshots,
            head_grace_millis,
            failing: Mutex::new((None, 0)),
        }
    }

    /// Runs one slice over at most `budget` keys (1,000 at most) at
    /// `now_millis`.
    ///
    /// Cost, all on the register store: one read of the cursor, one or two
    /// listings, one read a head and a candidate register, one descriptor read a distinct index, one
    /// conditional write of the cursor (none when the walk found nothing and
    /// the cursor is empty), one conditional delete a candidate; and the
    /// pins' reads when a register is a candidate.
    ///
    /// # Errors
    ///
    /// A budget of 0, or anything that fails before the removals: nothing
    /// is removed and the cursor does not move. The third failure in a row
    /// of one page claims it unjudged instead.
    pub fn slice(&self, budget: usize, now_millis: i64) -> Result<GroupSlice, JanitorError> {
        if budget == 0 {
            return Err(JanitorError::Refused(
                "an orphan slice needs a budget above 0",
            ));
        }
        // ALLOC: the cursor's key, once a slice.
        let key = format!("{}{REGISTER_CURSOR}", self.base);
        let mut buf = [0u8; CURSOR_BYTES];
        let (generation, cursor) = match self.state.read(&key, &mut buf)? {
            None => (ABSENT_GENERATION, String::new()),
            Some(read) => {
                let bytes = buf.get(..read.len).unwrap_or_default();
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| JanitorError::Pins("the register cursor is not UTF-8"))?;
                // ALLOC: one key.
                (read.generation, text.to_owned())
            }
        };
        let page = self.next_page(&cursor, budget.min(MAX_LIST_KEYS))?;
        if page.keys.is_empty() && cursor.is_empty() {
            return Ok(GroupSlice {
                cycle_ended: true,
                ..GroupSlice::default()
            });
        }
        match self.judge((&key, generation), &page, now_millis) {
            Ok(done) => {
                self.failing.lock().unwrap_or_else(|e| e.into_inner()).1 = 0;
                Ok(done)
            }
            Err(error) => self.failed((&key, generation), &cursor, &page, error),
        }
    }

    /// The next keys after `cursor`: commit registers, then heads.
    fn next_page(&self, cursor: &str, budget: usize) -> Result<Page, JanitorError> {
        // ALLOC: one key a key of the page, at most the budget.
        let mut keys = Vec::new();
        let in_heads = cursor.starts_with(HEADS);
        let mut more = false;
        if !in_heads {
            let after = (!cursor.is_empty()).then(|| [self.base.as_str(), cursor].concat());
            // LIST: the register store's commit registers, at most the budget.
            more = self.list(SEGMENTS, after.as_deref(), budget, &mut keys)?;
        }
        let left = budget.saturating_sub(keys.len());
        if !more && left > 0 {
            let after = in_heads.then(|| [self.base.as_str(), cursor].concat());
            // LIST: the register store's heads, what the budget leaves.
            more = self.list(HEADS, after.as_deref(), left, &mut keys)?;
        } else if !more {
            // The budget ended the registers: the heads are next.
            more = true;
        }
        let last = keys.last().and_then(|k| k.strip_prefix(&self.base));
        Ok(Page {
            // ALLOC: the last key.
            last: last.map(str::to_owned),
            keys,
            more,
        })
    }

    /// Lists up to `max` keys under `prefix` after `after` into `keys`;
    /// whether more follow.
    fn list(
        &self,
        prefix: &str,
        after: Option<&str>,
        max: usize,
        keys: &mut Vec<String>,
    ) -> Result<bool, JanitorError> {
        let prefix = [self.base.as_str(), prefix].concat();
        // LIST: one page of the register store's keys, at most the budget; a
        // register store other than the object store answers it in one call.
        let page = self.state.list(&prefix, after, max, &mut |key, _| {
            // ALLOC: one key, at most the budget.
            keys.push(key.to_owned());
        })?;
        Ok(page.truncated)
    }

    /// What the key at `key` is, reading a head; `None` for anything else.
    fn kind<'k>(&self, key: &'k str) -> Result<Option<(Kind<'k>, u64)>, JanitorError> {
        let rest = key.strip_prefix(&self.base).unwrap_or(key);
        if let Some(container) = rest.strip_prefix(SEGMENTS) {
            let parsed = container
                .strip_suffix(MANIFEST)
                .and_then(|c| c.strip_suffix('/'))
                .and_then(name::parse);
            return Ok(parsed.map(|c| (Kind::Register(c), 0)));
        }
        if !rest.starts_with(HEADS) || rest.starts_with(TEMPLATES) {
            return Ok(None);
        }
        // ALLOC: one head's bytes, at most MAX_SHARD_HEAD_BYTES.
        let mut buf = vec![0u8; MAX_SHARD_HEAD_BYTES];
        let Some(read) = self.state.read(key, &mut buf)? else {
            return Ok(None);
        };
        // A value that is no head is left, as a name this system did not write.
        let Ok(head) = ShardHead::parse(buf.get(..read.len).unwrap_or_default()) else {
            return Ok(None);
        };
        // A bucket member's head (its index a `bucket_head_index`, no index
        // name) and a head naming no incarnation stay.
        if head.index_uuid.is_none() || validate_index_or_alias(&head.index).is_err() {
            return Ok(None);
        }
        Ok(Some((Kind::Head(head), read.generation)))
    }

    /// Everything after the listing: kinds, descriptors, pins, the claim,
    /// the removals.
    fn judge(
        &self,
        cursor: (&str, u64),
        page: &Page,
        now_millis: i64,
    ) -> Result<GroupSlice, JanitorError> {
        let mut done = GroupSlice {
            keys: page.keys.len(),
            ..GroupSlice::default()
        };
        // ALLOC: one descriptor buffer, `descriptor_bytes`.
        let mut buf = vec![0u8; self.config.descriptor_bytes];
        // Every head of the page is read before any descriptor: a head is
        // keyed by name, so one read after a descriptor could name an
        // incarnation created since, and be taken for a gone one.
        // ALLOC: one entry a key that is a register or head, at most the budget.
        let mut kinds = Vec::new();
        for key in &page.keys {
            match self.kind(key)? {
                Some((kind, read)) => kinds.push((key.as_str(), kind, read)),
                None => done.left_unparsed = done.left_unparsed.saturating_add(1),
            }
        }
        // ALLOC: one entry a distinct index of the page, at most the budget.
        let mut live: BTreeMap<&str, Option<String>> = BTreeMap::new();
        for (_, kind, _) in &kinds {
            let index = kind.incarnation().0;
            if !live.contains_key(index) {
                let named = self
                    .descriptors
                    .get(index, &mut buf)?
                    // ALLOC: one uuid a distinct index.
                    .map(|record| record.uuid.into_owned());
                live.insert(index, named);
            }
        }
        // ALLOC: one entry a candidate, at most the budget.
        let mut candidates: Vec<Candidate<'_>> = Vec::new();
        for (key, kind, read) in &kinds {
            let (index, uuid) = kind.incarnation();
            if live.get(index).and_then(Option::as_deref) == Some(uuid) {
                continue;
            }
            match kind {
                Kind::Register(_) => {
                    done.registers = done.registers.saturating_add(1);
                    // The listing names no generation: one read a candidate.
                    let at = self.state.generation(key)?;
                    candidates.push((key, at, Some((index, uuid))));
                }
                Kind::Head(head) => {
                    done.heads = done.heads.saturating_add(1);
                    let lapsed = head
                        .lease_expires_at_millis
                        .saturating_add(self.head_grace_millis);
                    if head.owner_node_id.is_some() && now_millis < lapsed {
                        done.held = done.held.saturating_add(1);
                    } else {
                        candidates.push((key, *read, None));
                    }
                }
            }
        }
        let mut pins = IndexPins::new(self.config.max_pins);
        if done.registers > 0 {
            self.point_in_time.collect(&mut pins)?;
            self.snapshots.collect(&mut pins)?;
        }
        if !self.claim(cursor, page)? {
            done.lost_swap = true;
            return Ok(done);
        }
        done.cycle_ended = !page.more;
        for (key, generation, register) in candidates {
            if register.is_some_and(|(index, uuid)| pins.contains(index, uuid)) {
                done.pinned = done.pinned.saturating_add(1);
                continue;
            }
            if self.config.dry_run || self.state.delete(key, generation)? {
                done.removed = done.removed.saturating_add(1);
            } else {
                done.moved = done.moved.saturating_add(1);
            }
        }
        Ok(done)
    }

    /// Moves the cursor past the page with one conditional write: its last
    /// key, or empty when the page ends the cycle. `false` when another
    /// writer moved it first.
    fn claim(&self, (key, generation): (&str, u64), page: &Page) -> Result<bool, JanitorError> {
        let value = match (&page.last, page.more) {
            (Some(last), true) => last.as_bytes(),
            _ => &[],
        };
        let outcome = if generation == ABSENT_GENERATION {
            self.state.create(key, value)?
        } else {
            self.state.swap(key, generation, value)?
        };
        Ok(matches!(outcome, SwapOutcome::Applied(_)))
    }

    /// A failed page counts against its cursor; the third failure in a row
    /// claims the page without judging it.
    fn failed(
        &self,
        cursor_key: (&str, u64),
        cursor: &str,
        page: &Page,
        error: JanitorError,
    ) -> Result<GroupSlice, JanitorError> {
        let skip = {
            let mut failing = self.failing.lock().unwrap_or_else(|e| e.into_inner());
            if failing.0.as_deref() == Some(cursor) {
                failing.1 = failing.1.saturating_add(1);
            } else {
                // ALLOC: one cursor.
                *failing = (Some(cursor.to_owned()), 1);
            }
            failing.1 >= SKIP_AFTER
        };
        if !skip || page.keys.is_empty() {
            return Err(error);
        }
        let claimed = self.claim(cursor_key, page).unwrap_or(false);
        self.failing.lock().unwrap_or_else(|e| e.into_inner()).1 = 0;
        if !claimed {
            return Err(error);
        }
        Ok(GroupSlice {
            keys: page.keys.len(),
            cycle_ended: !page.more,
            skipped: true,
            ..GroupSlice::default()
        })
    }
}
