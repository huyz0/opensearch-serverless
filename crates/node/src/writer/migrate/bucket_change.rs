//! Changing one run's entry in place: marking it final, removing it, or
//! any edit a caller makes of the page that holds it; and leaving ended
//! follows out of the pages rewritten (slot moves at scale, AC-49).

use oss_blob::BlobStore;

use super::bucket::{
    Entry, Kind, MAX_PAGES, Page, State, TRIES, back_off, bucket_of, read_page, write_page,
};

/// Leaves out of `page` the entries of follows marked final, which nothing
/// reads: an older build marked them, where this one removes them.
/// Whether any was.
pub(super) fn drop_ended(page: &mut Page) -> bool {
    let before = page.entries.len();
    page.entries
        .retain(|e| !(e.kind == Kind::Replication && e.state == State::Final));
    page.entries.len() != before
}

/// The follows of bucket `bucket` not ended, as
/// [`super::bucket::scan_unended`] reads them, writing back without them
/// each page that still holds an ended follow, at the generation read: one
/// GET a page, and one conditional write a page with one, once. A write
/// lost to another is left to the next read.
///
/// # Errors
///
/// The store failing, or a page that is not one.
pub fn scan_pruning(store: &dyn BlobStore, base: &str, bucket: u32) -> Result<Vec<Entry>, String> {
    let mut unended = Vec::new();
    for number in 0..MAX_PAGES {
        let Some((mut page, at)) = read_page(store, base, bucket, number)? else {
            break;
        };
        if drop_ended(&mut page)
            && let Err(e) = write_page(store, base, (bucket, number), Some(at), &page)
        {
            oss_obs::warn!(
                "ended follows not pruned from a registry page",
                bucket = bucket,
                page = number,
                reason = e.as_str()
            );
        }
        let more = page.more;
        // ALLOC: the entries of one bucket, bounded by its pages.
        unended.extend(page.entries.into_iter().filter(|e| e.state != State::Final));
        if !more {
            break;
        }
    }
    Ok(unended)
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

/// Drops run `id`'s entry if it is still the run started at
/// `started_millis`: one GET a page walked to it, and one conditional write.
///
/// # Errors
///
/// The store failing, or pages that kept changing.
pub fn remove(
    store: &dyn BlobStore,
    base: &str,
    count: u32,
    id: &str,
    started_millis: u64,
) -> Result<(), String> {
    change(store, base, count, id, |entries, at| {
        if entries
            .get(at)
            .is_none_or(|e| e.started_millis != started_millis)
        {
            return false;
        }
        entries.remove(at);
        true
    })
}

/// Walks run `id`'s bucket to its entry and writes `edit` of the page,
/// when `edit` changed it. A run with no entry is left alone.
pub(crate) fn change(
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
        // An ended follow's entry is left out of any write of its page.
        drop_ended(&mut page);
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
            return Err("the registry bucket kept changing".to_owned());
        }
        back_off(tries);
    }
    Ok(())
}

#[cfg(test)]
#[path = "bucket_change_tests.rs"]
mod tests;
