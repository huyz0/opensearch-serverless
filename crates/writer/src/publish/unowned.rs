//! A publish recorded with no writer: a commit built off any writer.

use lucene_store::Directory;

use super::{PublishError, Published, ShardPublisher};

impl ShardPublisher {
    /// [`Self::publish`] with no writer recorded and no node-log position, as
    /// the Java's `SegmentPublisher.publish(store, term, null)`: a commit
    /// built off any writer (a split half), which the first writer taking the
    /// shard at `term` publishes over rather than being fenced as a second
    /// writer of that term.
    ///
    /// # Errors
    ///
    /// As [`Self::publish`]; [`PublishError::Foreign`] when a writer already
    /// published at `term`.
    pub fn publish_unowned(
        &mut self,
        dir: &dyn Directory,
        files: &[String],
        term: u64,
        now_millis: u64,
    ) -> Result<Published, PublishError> {
        self.publish_with(dir, files, term, None, -1, now_millis, false)
    }
}
