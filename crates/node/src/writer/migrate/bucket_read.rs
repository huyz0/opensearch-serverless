//! Reading the migration registry as a whole: the cluster's bucket count,
//! and the active runs of one bucket, for the node that owns it; and
//! marking a follow's entry paused.

use oss_blob::BlobStore;
use oss_blob::register::SwapOutcome;
use oss_doc::mapping::json::{Json, parse};

use super::bucket::{DEFAULT_BUCKETS, Entry, MAX_PAGES, State, read_page};

/// The key of the register holding the cluster's bucket count.
fn count_key(base: &str) -> String {
    // ALLOC: one key a call.
    format!("{base}count")
}

/// The cluster's bucket count: one GET, and one conditional create the
/// first time any node asks.
///
/// # Errors
///
/// The store failing, or a count register that holds no count.
pub fn count(store: &dyn BlobStore, base: &str) -> Result<u32, String> {
    let key = count_key(base);
    for _ in 0..super::bucket::TRIES {
        if let Some(count) = count_if_set(store, base)? {
            return Ok(count);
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

/// The cluster's bucket count, `None` while no run was ever registered: one
/// GET, and nothing written.
///
/// # Errors
///
/// The store failing, or a count register that holds no count.
pub fn count_if_set(store: &dyn BlobStore, base: &str) -> Result<Option<u32>, String> {
    let mut buf = [0u8; 64];
    let Some(read) = store
        .read_register(&count_key(base), &mut buf)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let text = buf.get(..read.len).unwrap_or_default();
    let doc = parse(text).map_err(|e| format!("the bucket count is not JSON: {}", e.reason))?;
    match doc.get("count") {
        Some(Json::Num(n)) => n
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| format!("the bucket count [{n}] is not a count")),
        _ => Err("the bucket count register holds no count".to_owned()),
    }
}

/// The active runs of bucket `bucket`: one GET a page of its chain, and
/// nothing written. A bucket never written is one GET.
///
/// # Errors
///
/// The store failing, or a page that is not one.
pub fn scan(store: &dyn BlobStore, base: &str, bucket: u32) -> Result<Vec<Entry>, String> {
    let mut active = scan_unended(store, base, bucket)?;
    active.retain(|e| e.state == State::Active);
    Ok(active)
}

/// The runs of bucket `bucket` not final, active and paused: one GET a
/// page of its chain, and nothing written.
///
/// # Errors
///
/// The store failing, or a page that is not one.
pub fn scan_unended(store: &dyn BlobStore, base: &str, bucket: u32) -> Result<Vec<Entry>, String> {
    let mut active = Vec::new();
    for page in 0..MAX_PAGES {
        let Some((read, _)) = read_page(store, base, bucket, page)? else {
            break;
        };
        // ALLOC: the entries of one bucket, bounded by its pages.
        active.extend(read.entries.into_iter().filter(|e| e.state != State::Final));
        if !read.more {
            break;
        }
    }
    Ok(active)
}

/// Marks follow `id`'s entry paused, or active again, if it is still the
/// follow started at `started_millis` and not final: one GET a page walked
/// to it, and one conditional write when the mark changes.
///
/// # Errors
///
/// The store failing, or pages that kept changing.
pub fn mark_paused(
    store: &dyn BlobStore,
    base: &str,
    count: u32,
    (id, started_millis): (&str, u64),
    paused: bool,
) -> Result<(), String> {
    let (from, to) = if paused {
        (State::Active, State::Paused)
    } else {
        (State::Paused, State::Active)
    };
    super::bucket_change::change(store, base, count, id, |entries, at| {
        let Some(entry) = entries.get_mut(at) else {
            return false;
        };
        if entry.started_millis != started_millis || entry.state != from {
            return false;
        }
        entry.state = to;
        true
    })
}
