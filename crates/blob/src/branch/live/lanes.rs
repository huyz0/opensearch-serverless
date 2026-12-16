//! Storage partitions are stable. A takeover changes who writes a
//! journal, never which journal owns a key.
use super::*;
use std::fmt::Write;

const MAX_WRITERS: usize = 64;

pub(super) fn roster(ids: &str) -> BlobResult<Vec<String>> {
    // ALLOC: at most MAX_WRITERS validated node identifiers.
    let mut writers = Vec::new();
    for id in ids.split(',') {
        if !valid(id) || writers.len() == MAX_WRITERS || writers.iter().any(|other| other == id) {
            return Err(INVALID);
        }
        // ALLOC: one writer id bounded by MAX_NAME.
        writers.push(id.to_owned());
    }
    if writers.len() < 2 {
        return Err(INVALID);
    }
    Ok(writers)
}

pub(super) fn positions(text: &str, width: usize) -> BlobResult<Vec<u64>> {
    // ALLOC: one revision per journal.
    let mut values = Vec::with_capacity(width);
    for n in text.split(',') {
        if values.len() == width {
            return Err(BAD);
        }
        values.push(n.parse().map_err(|_| BAD)?);
    }
    if values.len() != width {
        return Err(BAD);
    }
    Ok(values)
}

pub(super) fn write_positions(body: &mut String, values: &[u64]) -> BlobResult<()> {
    for (i, n) in values.iter().enumerate() {
        if i != 0 {
            body.push(',')
        }
        write!(body, "{n}").map_err(|_| BAD)?;
    }
    Ok(())
}

fn placement_key(k: &str) -> (&str, i32) {
    if let Some(index) = k.strip_prefix("indices/") {
        return (index, 0);
    }
    if let Some(rest) = k.strip_prefix("segments/")
        && let Some((shard, _)) = rest.split_once('/')
        && let Some((name, number)) = shard.rsplit_once('#')
        && let Some((index, _)) = name.split_once('#')
        && let Ok(n) = number.parse()
    {
        return (index, n);
    }
    if let Some(rest) = k.strip_prefix("shards/")
        && !rest.contains('/')
        && let Some((_, suffix)) = rest.split_once('-')
        && let Some((index, number)) = suffix.rsplit_once('#')
        && let Ok(n) = number.parse()
    {
        return (index, n);
    }
    if let Some(node) = k
        .strip_prefix("packs/")
        .and_then(|rest| rest.split('/').next())
    {
        return (node, 0);
    }
    (k, 0)
}

// Match oss-cluster's signed rendezvous weights and Java string ordering.
// The roster is part of the durable layout, independent of membership.
fn owner(index: &str, shard: i32, ids: &[String]) -> Option<usize> {
    let mut buf = [0u8; 12];
    let mut remaining = &mut buf[..];
    std::io::Write::write_fmt(&mut remaining, format_args!("{shard}")).ok()?;
    let used = 12usize.saturating_sub(remaining.len());
    let number = std::str::from_utf8(&buf[..used]).ok()?;
    let mut best: Option<(usize, i32)> = None;
    for (i, id) in ids.iter().enumerate() {
        let score = crate::murmur3(&[id, "/", index, "/", number]);
        if best.is_none_or(|(b, w)| {
            score > w || (score == w && id.encode_utf16().cmp(ids[b].encode_utf16()).is_lt())
        }) {
            best = Some((i, score))
        }
    }
    best.map(|(i, _)| i)
}

impl LiveStore {
    /// Provision independent journals in a new prefix. Supply a comma-separated
    /// roster of two to 64 stable writer IDs in the same order on every host.
    ///
    /// # Errors
    /// Invalid or duplicate names, an occupied prefix, or storage failure.
    pub fn initialize_writers(backing: &dyn BlobStore, base: &str, ids: &str) -> BlobResult<()> {
        Self::provision(backing, base, roster(ids)?, 0)
    }

    pub(super) fn load(
        backing: Arc<dyn BlobStore>,
        base: &str,
        deferred: bool,
    ) -> BlobResult<Self> {
        validate(base, None)?;
        // ALLOC: bounded source and control names.
        let marker = [base, "branch-live-v1"].concat();
        let state = Control::load(backing.as_ref(), &marker)?;

        // ALLOC: one bounded catalog per configured writer.
        let mut lanes = Vec::with_capacity(state.cursor.len());
        let width = state.cursor.len();
        let wide = width == WIDE;
        if state.versioned {
            versioned::storage(&*backing)?.enabled()?;
        }
        let mut changed = [false; WIDE];
        let tips = if state.versioned && !deferred {
            Some(versioned::discover(&*backing, base, &mut changed)?)
        } else if wide && deferred {
            // ALLOC: one 32 KiB lower bound. Both cursors and pins name
            // occupied slots, which remain occupied after compaction.
            let mut lower = state.cursor.clone();
            for (cut, _) in state.pins.values() {
                if let Some(cut) = cut {
                    for (n, &rev) in lower.iter_mut().zip(cut) {
                        *n = (*n).max(rev);
                    }
                }
            }
            Some(lower)
        } else if wide {
            Some(wide::discover(&*backing, base)?)
        } else {
            None
        };
        for (lane, cursor) in state.cursor.iter().copied().enumerate() {
            // ALLOC: one derived journal prefix per writer.
            let journal = if state.versioned {
                versioned::key(base, lane)
            } else if wide {
                wide::prefix(base, lane)
            } else if state.partitioned {
                // ALLOC: base prefix and fixed partition suffix.
                format!("{base}live-journal-v2/p{lane:02}/")
            } else if state.writers.is_empty() {
                [base, "live-journal-v2/"].concat()
            } else {
                // ALLOC: one bounded prefix and two ordinal digits.
                format!("{base}live-journal-v2/{lane:02}/")
            };
            // ALLOC: up to WIDE catalogs with shared backing.
            let c = Arc::new(Catalog {
                versions: state.versioned.then(|| versioned::Head::new(changed[lane])),
                lane,
                wide,
                logical: state.logical,
                // ALLOC: bounded source prefix per catalog.
                base: base.to_owned(),
                marker: marker.clone(),
                journal,
                backing: backing.clone(),
                tip: AtomicU64::new(0),
                verify_through: AtomicU64::new(tips.as_ref().map_or(0, |t| t[lane])),
                cache: Mutex::new(Cache::new(width)),
                writer: Mutex::new(()),
                evidence: Default::default(),
                dirty: AtomicBool::new(false),
            });
            let tip = if let Some(tips) = &tips {
                c.tip.store(tips[lane], Ordering::Release);
                tips[lane]
            } else {
                c.refresh()?
            };
            if tip < cursor
                || state
                    .pins
                    .values()
                    .any(|(cut, _)| cut.as_ref().is_some_and(|v| v[lane] > tip))
            {
                return Err(BAD);
            }
            let needs_collection = if state.versioned {
                changed[lane]
            } else {
                tip > cursor
            };
            if needs_collection {
                c.dirty.store(true, Ordering::Relaxed)
            }
            lanes.push(c);
        }
        if state.purge_candidate().is_some() {
            lanes[0].dirty.store(true, Ordering::Relaxed);
        }
        Ok(Self {
            // ALLOC: one timer per retiring branch in the bounded register.
            drains: Arc::new(Mutex::new(lifetime::observed(&state))),
            // ALLOC: one recovery wakeup shared by source clones.
            expiry_due: Arc::new(AtomicU64::new(state.wake())),
            recovery_offset: Arc::default(),
            deferred_gc: Arc::default(),
            gc_generation: Arc::new(AtomicU64::new(state.generation)),
            gc_turn: Arc::default(),
            sweep: Arc::default(),
            recovery_due: Arc::new(AtomicU64::new(state.recovery_time())),
            recoverable: false,
            // ALLOC: one 32-byte deployment identifier per open source.
            values: Arc::default(),
            deployment: state.id.into(),
            process: None,
            opened_generation: if deferred { 0 } else { state.generation },
            catalog: lanes[0].clone(),
            // ALLOC: one passive observer shared by source clones.
            observer: Arc::default(),
            // ALLOC: global decision observer shared by mount clones.
            watch: Arc::default(),
            lanes: lanes.into(),
            writers: state.writers.into(),
            partitioned: state.partitioned,

            cut: None,
            local: None,
            security: Arc::new(AtomicBool::new(state.security)),
        })
    }

    pub(super) fn route(&self, key: &str) -> BlobResult<&Catalog> {
        if let Some(layout) = self.partitions() {
            let (name, shard) = placement_key(key.strip_prefix(self.base()).ok_or(INVALID)?);
            let p = layout.partition(name, u32::try_from(shard).map_err(|_| INVALID)?);
            return Ok(&self.lanes[usize::from(p)]);
        }
        if self.writers.is_empty() {
            return Ok(&self.catalog);
        }
        let k = key.strip_prefix(self.base()).ok_or(INVALID)?;
        if let Some(node) = k
            .strip_prefix("packs/")
            .and_then(|rest| rest.split('/').next())
            && let Some(i) = self.writers.iter().position(|id| id == node)
        {
            return Ok(&self.lanes[i]);
        }
        let (index, shard) = placement_key(k);
        let i = owner(index, shard, &self.writers).ok_or(BAD)?;
        self.lanes.get(i).map(AsRef::as_ref).ok_or(BAD)
    }

    // At the instant of the last LIST all earlier tips must still have
    // been current if their next slots are absent afterwards. A compacted
    // slot stays occupied, so no ABA is possible.
    pub(super) fn snapshot(&self) -> BlobResult<Vec<u64>> {
        if self.catalog.wide {
            return self.wide_snapshot();
        }
        // ALLOC: a bounded vector, independent of the number of indices.
        let mut cuts = vec![0; self.lanes.len()];
        let mut pivot = self.lanes.len().saturating_sub(1);
        'retry: for _ in 0..8 {
            for lane in self.lanes.iter().filter(|c| c.lane != pivot) {
                cuts[lane.lane] = lane.latest()?;
            }
            cuts[pivot] = self.lanes[pivot].latest()?;
            for lane in self.lanes.iter().filter(|c| c.lane != pivot) {
                let next = cuts[lane.lane].checked_add(1).ok_or(BAD)?;
                if lane.backing.head(&lane.slot(next))?.is_some() {
                    // The last journal can publish throughout validation.
                    pivot = lane.lane;
                    continue 'retry;
                }
            }
            return Ok(cuts);
        }
        Err(BlobError::Conflict)
    }

    pub(super) fn merged_page(
        &self,
        prefix: &str,
        after: &str,
        max: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        // Every file below a complete shard or producer prefix is
        // co-located. Avoid probing unrelated journals on recovery.
        let relative = prefix.strip_prefix(self.base()).ok_or(INVALID)?;
        let local = ["segments/", "packs/"].iter().any(|p| {
            relative
                .strip_prefix(p)
                .and_then(|r| r.split_once('/'))
                .is_some_and(|(name, _)| {
                    !name.is_empty()
                        && (*p == "packs/"
                            || name
                                .rsplit_once('#')
                                .is_some_and(|(s, n)| s.contains('#') && n.parse::<u32>().is_ok()))
                })
        });
        let single = if self.catalog.wide && local {
            Some(self.route(prefix)?.lane)
        } else {
            None
        };
        // ALLOC: retain only the smallest max keys across all journals.
        let mut rows = std::collections::BTreeMap::new();
        'retry: for attempt in 0..2 {
            rows.clear();
            let mut truncated = false;
            let tips = if self.catalog.wide && self.cut.is_none() && single.is_none() {
                Some(self.discover_tips()?)
            } else {
                None
            };
            for lane in self
                .lanes
                .iter()
                .filter(|c| single.is_none_or(|i| i == c.lane))
            {
                let tip = match &tips {
                    Some(v) => v[lane.lane],
                    None => self.tip(lane)?,
                };
                let result = lane.page(tip, prefix, after, max, &mut |k, n| {
                    // ALLOC: one bounded key per staged result.
                    rows.insert(k.to_owned(), n);
                    if rows.len() > max {
                        rows.pop_last();
                        truncated = true
                    }
                });
                match result {
                    Err(BlobError::Unavailable) if attempt == 0 && self.cut.is_none() => {
                        continue 'retry;
                    }
                    result => truncated |= result?.truncated,
                }
            }
            for (k, n) in &rows {
                visit(k, *n)
            }
            return Ok(ListPage {
                keys: rows.len(),
                truncated,
            });
        }
        Err(BlobError::Unavailable)
    }
}
