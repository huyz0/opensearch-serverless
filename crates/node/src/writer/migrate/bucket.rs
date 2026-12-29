//! The migration registry: every run has an entry in one of a fixed count
//! of bucket registers, so an administrator can page through them and a
//! node that owns a bucket can find the runs in it without a LIST.
//!
//! The count is chosen once for a cluster, in `<base>migration-buckets/count`.
//! Bucket `b` is a chain of page registers `<base>migration-buckets/<b>/<p>`,
//! each at most [`MAX_PAGE_BYTES`], `more` set on every page but the last.
//! An entry is a static summary of a run: its id, kind, source, target and
//! a coarse state. It is added before the run's record is created and
//! marked final after the record is, so a bucket may name a run that has no
//! record, or call active one that ended; the record is the truth.

use oss_blob::BlobStore;
use oss_blob::register::SwapOutcome;
use oss_doc::mapping::json::{Json, parse, write_str};

/// The bucket count of a cluster that has none recorded yet.
pub const DEFAULT_BUCKETS: u32 = 1024;

/// The most bytes of one page of a bucket.
pub const MAX_PAGE_BYTES: usize = 32 << 10;

/// The most pages a bucket chains: with [`MAX_PAGE_BYTES`], about 64,000
/// runs in one bucket.
pub const MAX_PAGES: u32 = 256;

/// Times a page write is made again on a page another node moved.
const TRIES: u32 = 16;

/// Waits a little after a lost conditional write, longer each try and
/// spread by the clock, so writers racing on one page fall out of step.
fn back_off(tries: u32) {
    let spread = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::from(d.subsec_nanos() % 1_000));
    let micros = u64::from(tries.min(10))
        .saturating_mul(500)
        .saturating_add(spread);
    std::thread::sleep(std::time::Duration::from_micros(micros));
}

/// What a registered run is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A migration in one cluster (ADR 0220).
    Migration,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Migration => "migration",
        }
    }

    fn of(name: &str) -> Option<Self> {
        (name == "migration").then_some(Self::Migration)
    }
}

/// A registered run's state, as coarse as its bucket needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Started and not known to have ended.
    Active,
    /// Its record reached a final phase.
    Final,
}

impl State {
    /// The state's name in a page and a listing.
    pub fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Final => "final",
        }
    }

    fn of(name: &str) -> Option<Self> {
        match name {
            "active" => Some(Self::Active),
            "final" => Some(Self::Final),
            _ => None,
        }
    }
}

/// One run's entry in its bucket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The run's id.
    pub id: String,
    /// What the run is.
    pub kind: Kind,
    /// The index it reads.
    pub source: String,
    /// The index it writes.
    pub target: String,
    /// Where it is, coarsely.
    pub state: State,
    /// When the run its record names started (a resume starts it again):
    /// fences a final mark to the run that wrote it, and lets an owner
    /// wait out a start still between its entry and its record.
    pub started_millis: u64,
}

impl Entry {
    /// Appends the entry's JSON object to `out`.
    pub fn write_json(&self, out: &mut String) {
        out.push_str("{\"id\":");
        write_str(out, &self.id);
        out.push_str(",\"kind\":\"");
        out.push_str(self.kind.name());
        out.push_str("\",\"source\":");
        write_str(out, &self.source);
        out.push_str(",\"target\":");
        write_str(out, &self.target);
        out.push_str(",\"state\":\"");
        out.push_str(self.state.name());
        out.push_str("\",\"started_millis\":");
        out.push_str(&self.started_millis.to_string());
        out.push('}');
    }

    fn of(doc: &Json) -> Option<Self> {
        let text = |key: &str| match doc.get(key) {
            Some(Json::Str(s)) => Some(s.clone()),
            _ => None,
        };
        Some(Self {
            id: text("id")?,
            kind: Kind::of(&text("kind")?)?,
            source: text("source")?,
            target: text("target")?,
            state: State::of(&text("state")?)?,
            started_millis: match doc.get("started_millis") {
                Some(Json::Num(n)) => n.parse().ok()?,
                _ => return None,
            },
        })
    }
}

/// One page of a bucket.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    /// Its entries, in the order they were added.
    pub entries: Vec<Entry>,
    /// Items this build cannot read (a kind or a state of a later build),
    /// written back as they were so a rolling upgrade loses none.
    pub unread: Vec<Json>,
    /// Whether the bucket has a later page.
    pub more: bool,
}

impl Page {
    fn to_json(&self) -> String {
        // ALLOC: one page, bounded by MAX_PAGE_BYTES before it is written.
        let mut out =
            String::with_capacity(self.entries.len().saturating_mul(96).saturating_add(64));
        out.push_str("{\"entries\":[");
        for (n, entry) in self.entries.iter().enumerate() {
            if n > 0 {
                out.push(',');
            }
            entry.write_json(&mut out);
        }
        for (n, item) in self.unread.iter().enumerate() {
            if n > 0 || !self.entries.is_empty() {
                out.push(',');
            }
            out.push_str(&item.to_json());
        }
        out.push_str("],\"more\":");
        out.push_str(if self.more { "true" } else { "false" });
        out.push('}');
        out
    }

    fn parse(text: &[u8]) -> Result<Self, String> {
        let doc =
            parse(text).map_err(|e| format!("a migration bucket is not JSON: {}", e.reason))?;
        let Some(Json::Arr(items)) = doc.get("entries") else {
            return Err("a migration bucket has no [entries]".to_owned());
        };
        let mut page = Self {
            more: matches!(doc.get("more"), Some(Json::Bool(true))),
            ..Self::default()
        };
        for item in items {
            match Entry::of(item) {
                // ALLOC: one entry an item of a page under MAX_PAGE_BYTES.
                Some(entry) => page.entries.push(entry),
                // ALLOC: one item of a page under MAX_PAGE_BYTES.
                None => page.unread.push(item.clone()),
            }
        }
        Ok(page)
    }

    /// Whether the page names run `id`, read or not.
    fn names(&self, id: &str) -> bool {
        self.entries.iter().any(|e| e.id == id)
            || self
                .unread
                .iter()
                .any(|item| matches!(item.get("id"), Some(Json::Str(s)) if s == id))
    }
}

/// The key of the register holding the cluster's bucket count.
fn count_key(base: &str) -> String {
    // ALLOC: one key a call.
    format!("{base}migration-buckets/count")
}

/// The key of page `page` of bucket `bucket`.
pub fn page_key(base: &str, bucket: u32, page: u32) -> String {
    // ALLOC: one key a call.
    format!("{base}migration-buckets/{bucket}/{page}")
}

/// The cluster's bucket count: one GET, and one conditional create the
/// first time any node asks.
///
/// # Errors
///
/// The store failing, or a count register that holds no count.
pub fn count(store: &dyn BlobStore, base: &str) -> Result<u32, String> {
    let key = count_key(base);
    for _ in 0..TRIES {
        let mut buf = [0u8; 64];
        if let Some(read) = store
            .read_register(&key, &mut buf)
            .map_err(|e| e.to_string())?
        {
            let text = buf.get(..read.len).unwrap_or_default();
            let doc =
                parse(text).map_err(|e| format!("the bucket count is not JSON: {}", e.reason))?;
            return match doc.get("count") {
                Some(Json::Num(n)) => n
                    .parse::<u32>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| format!("the bucket count [{n}] is not a count")),
                _ => Err("the bucket count register holds no count".to_owned()),
            };
        }
        // ALLOC: one short body, once for the cluster.
        let body = format!("{{\"count\":{DEFAULT_BUCKETS}}}");
        match store
            .create_register(&key, body.as_bytes())
            .map_err(|e| e.to_string())?
        {
            SwapOutcome::Applied(_) => return Ok(DEFAULT_BUCKETS),
            // Another node chose it first: read what it chose.
            SwapOutcome::Conflict(_) => {}
        }
    }
    Err("the bucket count kept changing".to_owned())
}

/// The bucket of run `id` among `count`: FNV-1a over its bytes, so every
/// node and build agrees.
pub fn bucket_of(id: &str, count: u32) -> u32 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in id.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    u32::try_from(hash.checked_rem(u64::from(count)).unwrap_or(0)).unwrap_or(0)
}

/// Page `page` of bucket `bucket` and its generation, or none: one GET.
///
/// # Errors
///
/// The store failing, or a page that is not one.
pub fn read_page(
    store: &dyn BlobStore,
    base: &str,
    bucket: u32,
    page: u32,
) -> Result<Option<(Page, u64)>, String> {
    // ALLOC: one buffer a read, MAX_PAGE_BYTES and a margin, so a page a
    // later build wrote a little larger still reads.
    let mut buf = vec![0u8; MAX_PAGE_BYTES.saturating_mul(2)];
    let Some(read) = store
        .read_register(&page_key(base, bucket, page), &mut buf)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let text = buf.get(..read.len).unwrap_or_default();
    Ok(Some((Page::parse(text)?, read.generation)))
}

/// Writes `page` over generation `at` (none: a new page), by a conditional
/// write; whether it landed.
fn write_page(
    store: &dyn BlobStore,
    base: &str,
    (bucket, number): (u32, u32),
    at: Option<u64>,
    page: &Page,
) -> Result<bool, String> {
    let key = page_key(base, bucket, number);
    let text = page.to_json();
    if text.len() > MAX_PAGE_BYTES {
        return Err(format!(
            "migration bucket {bucket} page {number} would pass its bound"
        ));
    }
    let outcome = match at {
        None => store.create_register(&key, text.as_bytes()),
        Some(at) => store.swap_register(&key, at, text.as_bytes()),
    }
    .map_err(|e| e.to_string())?;
    Ok(matches!(outcome, SwapOutcome::Applied(_)))
}

/// Whether `page` with `entry` added still fits a page, `more` as it is
/// (`false` is the longer form).
fn fits(page: &Page, entry: &Entry) -> bool {
    let mut item = String::new();
    entry.write_json(&mut item);
    page.to_json()
        .len()
        .saturating_add(item.len())
        .saturating_add(1)
        <= MAX_PAGE_BYTES
}

/// Puts `entry` in its bucket among `count`: an entry for the same id is
/// made `entry` (a resume), else it goes into the first page with room.
/// One GET a page of the chain, every page read so an id is never named
/// twice, and one conditional write unless the entry is there already.
///
/// # Errors
///
/// The store failing, every page of [`MAX_PAGES`] full, or pages that
/// kept changing.
pub fn put(store: &dyn BlobStore, base: &str, count: u32, entry: &Entry) -> Result<(), String> {
    let bucket = bucket_of(&entry.id, count);
    let mut tries: u32 = 0;
    'walk: loop {
        if tries >= TRIES {
            return Err("the migration bucket kept changing".to_owned());
        }
        if tries > 0 {
            back_off(tries);
        }
        tries = tries.saturating_add(1);
        // The first page with room, and the last page read.
        let mut room: Option<(u32, Page, u64)> = None;
        let mut number: u32 = 0;
        loop {
            let (mut page, at) = match read_page(store, base, bucket, number)? {
                Some((page, at)) => (page, Some(at)),
                None => (Page::default(), None),
            };
            if let Some(found) = page.entries.iter_mut().find(|e| e.id == entry.id) {
                if found == entry {
                    return Ok(());
                }
                found.clone_from(entry);
                let at = at.ok_or("a page with entries has a generation")?;
                if write_page(store, base, (bucket, number), Some(at), &page)? {
                    return Ok(());
                }
                continue 'walk;
            }
            if page.names(&entry.id) {
                // A later build's entry for the id: left as it is.
                return Ok(());
            }
            if room.is_none() && fits(&page, entry) {
                if let Some(at) = at {
                    room = Some((number, page.clone(), at));
                } else {
                    // The chain ends at a page that was never made: the
                    // entry goes there unless an earlier page has room.
                    page.entries.push(entry.clone());
                    if write_page(store, base, (bucket, number), None, &page)? {
                        return Ok(());
                    }
                    continue 'walk;
                }
            }
            if !page.more {
                if let Some((at_number, mut with, generation)) = room {
                    with.entries.push(entry.clone());
                    if write_page(store, base, (bucket, at_number), Some(generation), &with)? {
                        return Ok(());
                    }
                    continue 'walk;
                }
                // Every page is full: the next is named before it is made,
                // so a reader walking the chain never stops short of an
                // entry.
                if number.saturating_add(1) >= MAX_PAGES {
                    return Err(format!(
                        "migration bucket {bucket} holds {MAX_PAGES} full pages, the most it may"
                    ));
                }
                page.more = true;
                let at = at.ok_or("a full page has a generation")?;
                if !write_page(store, base, (bucket, number), Some(at), &page)? {
                    continue 'walk;
                }
            }
            number = number.saturating_add(1);
        }
    }
}

/// Marks run `id` final in its bucket, if its entry is the run that
/// started at `started_millis`: a mark from a run a resume replaced is
/// not applied. One GET a page walked to it, and one conditional write.
///
/// # Errors
///
/// The store failing, or pages that kept changing.
pub fn mark_final(
    store: &dyn BlobStore,
    base: &str,
    count: u32,
    id: &str,
    started_millis: u64,
) -> Result<(), String> {
    change(store, base, count, id, |entries, at| {
        let Some(entry) = entries.get_mut(at) else {
            return false;
        };
        if entry.started_millis != started_millis || entry.state == State::Final {
            return false;
        }
        entry.state = State::Final;
        true
    })
}

/// Drops run `id`'s entry: one GET a page walked to it, and one
/// conditional write.
///
/// # Errors
///
/// The store failing, or pages that kept changing.
pub fn remove(store: &dyn BlobStore, base: &str, count: u32, id: &str) -> Result<(), String> {
    change(store, base, count, id, |entries, at| {
        entries.remove(at);
        true
    })
}

/// Walks run `id`'s bucket to its entry and writes `edit` of the page,
/// when `edit` changed it. A run with no entry is left alone.
fn change(
    store: &dyn BlobStore,
    base: &str,
    count: u32,
    id: &str,
    edit: impl Fn(&mut Vec<Entry>, usize) -> bool,
) -> Result<(), String> {
    let bucket = bucket_of(id, count);
    let mut number: u32 = 0;
    let mut tries: u32 = 0;
    while number < MAX_PAGES {
        let Some((mut page, at)) = read_page(store, base, bucket, number)? else {
            return Ok(());
        };
        let Some(found) = page.entries.iter().position(|e| e.id == id) else {
            if !page.more {
                return Ok(());
            }
            number = number.saturating_add(1);
            continue;
        };
        if !edit(&mut page.entries, found) {
            return Ok(());
        }
        if write_page(store, base, (bucket, number), Some(at), &page)? {
            return Ok(());
        }
        tries = tries.saturating_add(1);
        if tries >= TRIES {
            return Err("the migration bucket kept changing".to_owned());
        }
        back_off(tries);
    }
    Ok(())
}

#[cfg(test)]
#[path = "bucket_tests.rs"]
mod tests;
