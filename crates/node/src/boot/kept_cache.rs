//! A disk tier kept across a clean restart (`serverless.node.page_cache_keep`):
//! what its load found is logged at start, and the process saves it once
//! the node has retired and released its lease (`Node::kept_cache`), so the
//! save's disk syncs never hold the retire's deadline or the lease.

use std::sync::Arc;

use lucene_store::page_cache::PageCache;

/// A page cache whose disk tier is kept, to save at the end of the process.
#[derive(Clone)]
pub struct KeptCache(Arc<PageCache>);

impl std::fmt::Debug for KeptCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeptCache")
    }
}

impl KeptCache {
    /// Saves the tier for the next start: call it after the node retired.
    /// The tier then serves and stores nothing more. A failure leaves the
    /// next start empty, which is only colder.
    pub fn save(self) {
        save(&self.0);
    }
}

/// The cache, when its disk tier is kept, with what opening it found logged.
pub(super) fn opened(cache: &Arc<PageCache>) -> Option<KeptCache> {
    let kept = cache.kept_tier()?;
    match &kept.empty_because {
        None => oss_obs::info!(
            "page cache disk tier loaded",
            pages = kept.pages,
            bytes = kept.bytes
        ),
        Some(why) => oss_obs::info!("page cache disk tier starts empty", reason = why.as_str()),
    }
    Some(KeptCache(Arc::clone(cache)))
}

/// Whether a page under `key` may be kept: only keys that name the blob
/// they were read from, never the inline files of an empty commit, which
/// share one name for every shard.
pub(crate) fn keepable(key: &str) -> bool {
    lucene_store::is_versioned_key(key) && !key.ends_with(":<inline>")
}

fn save(cache: &PageCache) {
    let started = std::time::Instant::now();
    match cache.save_disk(&keepable) {
        Ok(Some(saved)) => oss_obs::info!(
            "page cache disk tier saved",
            pages = saved.pages,
            bytes = saved.bytes,
            index_bytes = saved.index_bytes,
            millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
        ),
        Ok(None) => {}
        Err(e) => oss_obs::info!(
            "page cache disk tier not saved; the next start is empty",
            error = e.to_string().as_str()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_keys_naming_their_blob_are_kept() {
        assert!(keepable("b/i/0/t=1\u{0}_0.cfs\u{0}10\u{0}p\u{0}v5:a/b/c"));
        assert!(!keepable("b/i/0/t=1\u{0}_0.cfs\u{0}10\u{0}p"));
        assert!(!keepable(
            "b/i/0/t=1\u{0}segments_1\u{0}10\u{0}p\u{0}v8:<inline>"
        ));
    }
}
