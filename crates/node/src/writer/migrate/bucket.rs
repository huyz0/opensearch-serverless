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
const TRIES: u32 = 8;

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
        out.push_str("\"}");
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
        })
    }
}

/// One page of a bucket.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// Its entries, in the order they were added.
    pub entries: Vec<Entry>,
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
        out.push_str("],\"more\":");
        out.push_str(if self.more { "true" } else { "false" });
        out.push('}');
        out
    }

    fn parse(text: &[u8]) -> Result<Self, String> {
        let doc =
            parse(text).map_err(|e| format!("a migration bucket is not JSON: {}", e.reason))?;
        let entries = match doc.get("entries") {
            // ALLOC: one entry an item of a page under MAX_PAGE_BYTES.
            Some(Json::Arr(items)) => items.iter().filter_map(Entry::of).collect(),
            _ => return Err("a migration bucket has no [entries]".to_owned()),
        };
        Ok(Self {
            entries,
            more: matches!(doc.get("more"), Some(Json::Bool(true))),
        })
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
    // ALLOC: one buffer a read, MAX_PAGE_BYTES.
    let mut buf = vec![0u8; MAX_PAGE_BYTES];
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
    let outcome = match at {
        None => store.create_register(&key, text.as_bytes()),
        Some(at) => store.swap_register(&key, at, text.as_bytes()),
    }
    .map_err(|e| e.to_string())?;
    Ok(matches!(outcome, SwapOutcome::Applied(_)))
}

/// Whether `page` with `entry` added still fits a page.
fn fits(page: &Page, entry: &Entry) -> bool {
    let mut probe = page.clone();
    probe.entries.push(entry.clone());
    probe.more = true;
    probe.to_json().len() <= MAX_PAGE_BYTES
}

/// Adds `entry` to its bucket among `count`: one GET and one conditional
/// write when its first page has room. An entry for the same id already
/// there is left as it is.
///
/// # Errors
///
/// The store failing, a bucket past [`MAX_PAGES`], or pages that kept
/// changing.
pub fn add(store: &dyn BlobStore, base: &str, count: u32, entry: &Entry) -> Result<(), String> {
    let bucket = bucket_of(&entry.id, count);
    let mut number: u32 = 0;
    let mut tries: u32 = 0;
    while number < MAX_PAGES {
        if tries >= TRIES {
            return Err("the migration bucket kept changing".to_owned());
        }
        let (mut page, at) = match read_page(store, base, bucket, number)? {
            Some((page, at)) => (page, Some(at)),
            None => (Page::default(), None),
        };
        if page.entries.iter().any(|e| e.id == entry.id) {
            return Ok(());
        }
        if fits(&page, entry) && !page.more {
            page.entries.push(entry.clone());
            if write_page(store, base, (bucket, number), at, &page)? {
                return Ok(());
            }
            tries = tries.saturating_add(1);
            continue;
        }
        if !page.more {
            // Full: the next page is named before it is made, so a reader
            // walking the chain never stops short of an entry.
            page.more = true;
            if !write_page(store, base, (bucket, number), at, &page)? {
                tries = tries.saturating_add(1);
                continue;
            }
        }
        number = number.saturating_add(1);
    }
    Err(format!(
        "migration bucket {bucket} holds {MAX_PAGES} pages, the most it may"
    ))
}

/// Marks run `id`'s entry `state`, or drops it when `state` is none: one
/// GET a page walked to it, and one conditional write. A run with no entry
/// is left alone.
///
/// # Errors
///
/// The store failing, or pages that kept changing.
pub fn set(
    store: &dyn BlobStore,
    base: &str,
    count: u32,
    id: &str,
    state: Option<State>,
) -> Result<(), String> {
    let bucket = bucket_of(id, count);
    let mut number: u32 = 0;
    let mut tries: u32 = 0;
    while number < MAX_PAGES {
        let Some((mut page, at)) = read_page(store, base, bucket, number)? else {
            return Ok(());
        };
        let Some(at_entry) = page.entries.iter().position(|e| e.id == id) else {
            if !page.more {
                return Ok(());
            }
            number = number.saturating_add(1);
            continue;
        };
        match state {
            Some(state) if page.entries[at_entry].state == state => return Ok(()),
            Some(state) => page.entries[at_entry].state = state,
            None => {
                page.entries.remove(at_entry);
            }
        }
        if write_page(store, base, (bucket, number), Some(at), &page)? {
            return Ok(());
        }
        tries = tries.saturating_add(1);
        if tries >= TRIES {
            return Err("the migration bucket kept changing".to_owned());
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "bucket_tests.rs"]
mod tests;
