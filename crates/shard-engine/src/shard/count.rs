//! The live document count of a shard's last commit (ADR 0111).

use lucene_search::directory_reader::{ExistsDocs, SegmentReader};

use super::Shard;

/// The field that holds the path of a nested child document.
const NESTED_PATH: &str = "_nested_path";
/// The field only a root document has.
const ROOT_MARK: &str = "_primary_term";

/// The live root documents of `segment`: its live documents without the
/// nested children, which the plugin's `docs.count` leaves out.
///
/// A segment with no nested child is `num_docs` and costs one lookup of the
/// field's statistics. One with children and no deletion is `num_docs` less
/// the children, read from the same statistics. Only a nested segment with
/// deletions reads which documents are roots, a bit per document.
fn roots(segment: &SegmentReader) -> u64 {
    let live = u64::try_from(segment.num_docs()).unwrap_or(0);
    let children = match segment.field_stats(NESTED_PATH) {
        Ok(Some((_, docs))) if docs > 0 => u64::try_from(docs).unwrap_or(0),
        // No child here, or the statistics cannot be read: every live
        // document counts, as before.
        _ => return live,
    };
    // No live-docs mask means no deletion, so `live` is `max_doc`.
    if segment.live_docs().is_none() {
        return live.saturating_sub(children);
    }
    match segment.doc_values_exists_docs(ROOT_MARK) {
        Ok(Some(ExistsDocs::Bits(mut marked))) => {
            if let Some(alive) = segment.live_docs() {
                marked.and(alive);
            }
            u64::try_from(marked.cardinality()).unwrap_or(live)
        }
        _ => live,
    }
}

impl Shard<'_> {
    /// The live documents of the commit the last [`Shard::refresh`] made: the
    /// sum over the segments of the reader it opened, nested child documents
    /// left out as the plugin's `docs.count` leaves them. None when the shard
    /// has no commit.
    #[must_use]
    pub fn live_docs(&self) -> Option<u64> {
        let reader = self.reader.as_ref()?;
        Some(
            reader
                .segment_readers()
                .iter()
                .map(roots)
                .fold(0u64, u64::saturating_add),
        )
    }
}

impl Shard<'_> {
    /// What `count` reads from the shard's writes so far: a refresh first,
    /// which commits to the shard's own directory and publishes nothing,
    /// then `count` over the reader it opened. Zero for a shard with no
    /// commit.
    ///
    /// # Errors
    ///
    /// The refresh's, or `count`'s.
    pub fn count_with(
        &mut self,
        count: &dyn Fn(&lucene_search::directory_reader::DirectoryReader) -> Result<u64, String>,
    ) -> Result<u64, String> {
        self.refresh()?;
        match self.reader.as_ref() {
            Some(reader) => count(reader),
            None => Ok(0),
        }
    }

    /// The live root documents after a refresh: [`Shard::live_docs`] of the
    /// shard's writes so far. Zero for a shard with no commit.
    ///
    /// # Errors
    ///
    /// The refresh's.
    pub fn refreshed_live_docs(&mut self) -> Result<u64, String> {
        self.refresh()?;
        Ok(self.live_docs().unwrap_or(0))
    }
}

impl Shard<'_> {
    /// `read` over the reader a refresh opens, which commits to the
    /// shard's own directory and publishes nothing; `None` for a shard
    /// with no commit.
    ///
    /// # Errors
    ///
    /// The refresh's, or `read`'s.
    pub fn refreshed_with<T>(
        &mut self,
        read: impl FnOnce(
            Option<&lucene_search::directory_reader::DirectoryReader>,
        ) -> Result<T, String>,
    ) -> Result<T, String> {
        self.refresh()?;
        read(self.reader.as_ref())
    }
}
