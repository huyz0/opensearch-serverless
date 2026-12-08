//! The partition a write belongs to in a context-aware index: the value of
//! the mapping's grouping field, so a segment holds one partition.

use lucene_index::index_writer::SegmentPartitioning;

use super::{Refused, Shard};
use crate::mapping::MappingError;
use crate::mapping::json::{Json, parse};

/// The grouping field's value in `source` as the partition name, or `None`
/// when the source does not hold one (a missing field, a null, an array or
/// an object), which takes the default partition.
fn partition_of(field: &str, source: &[u8]) -> Option<String> {
    // ALLOC: the document's value tree, bounded by the source, freed on return.
    let Json::Obj(root) = parse(source).ok()? else {
        return None;
    };
    let mut node = &root;
    let mut path = field.split('.').peekable();
    while let Some(name) = path.next() {
        let (_, value) = node.iter().find(|(k, _)| k == name)?;
        if path.peek().is_none() {
            // ALLOC: one partition name, bounded by the grouping value.
            return match value {
                Json::Str(s) => Some(s.clone()),
                Json::Num(n) => Some(n.clone()),
                // ALLOC: "true" or "false".
                Json::Bool(b) => Some(b.to_string()),
                _ => None,
            };
        }
        let Json::Obj(inner) = value else {
            return None;
        };
        node = inner;
    }
    None
}

impl Shard<'_> {
    /// Keeps each segment to one partition (`index.context_aware.enabled`):
    /// the segments record their partition as stock's context-aware
    /// segments do. The partition is the value of `field` in a document;
    /// with no field every document takes the default partition. A document
    /// of a partition past `max_partitions` named since the last refresh is
    /// refused (the default partition, a delete's tombstone, never is).
    #[must_use]
    pub fn with_context_aware(mut self, field: Option<&str>, max_partitions: usize) -> Self {
        self.writer
            .set_segment_partitioning(Some(SegmentPartitioning::opensearch()));
        self.context_aware = true;
        self.max_partitions = max_partitions;
        // ALLOC: one field name a shard, for its lifetime.
        self.grouping = field.map(str::to_owned);
        self
    }

    /// Names the partition of the document about to be written, flushing
    /// the buffer when it holds another; `source` is `None` for a write with
    /// no document (a delete's tombstone), which takes the default partition.
    /// `bounded` is false for a replayed write, which `max_partitions` never refuses.
    pub(super) fn enter_partition(
        &mut self,
        source: Option<&[u8]>,
        bounded: bool,
    ) -> Result<(), Refused> {
        if !self.context_aware {
            return Ok(());
        }
        let partition = self
            .grouping
            .as_deref()
            .zip(source)
            .and_then(|(field, s)| partition_of(field, s));
        if let Some(p) = &partition
            && !self.partitions.contains(p)
        {
            // A replayed write was accepted once: its partition is never refused.
            if bounded && self.partitions.len() >= self.max_partitions {
                // ALLOC: error path; one message.
                return Err(Refused::Mapping(MappingError::of_kind(
                    "circuit_breaking_exception",
                    &format!(
                        "[index.context_aware.max_partitions] of [{}] is reached: the shard takes no more partitions until its next refresh",
                        self.max_partitions
                    ),
                )));
            }
            // ALLOC: one name a partition, at most `max_partitions` a refresh.
            self.partitions.insert(p.clone());
        }
        self.writer
            .set_buffer_partition(partition.as_deref())
            .map_err(|e| Self::engine(&e))
    }
}

#[cfg(test)]
mod tests {
    use super::partition_of;

    #[test]
    fn the_partition_is_the_grouping_fields_scalar_value() {
        assert_eq!(partition_of("t", br#"{"t":"a"}"#), Some("a".into()));
        assert_eq!(partition_of("t", br#"{"t":7}"#), Some("7".into()));
        assert_eq!(partition_of("t", br#"{"t":true}"#), Some("true".into()));
        assert_eq!(partition_of("o.t", br#"{"o":{"t":"x"}}"#), Some("x".into()));
    }

    #[test]
    fn a_missing_or_non_scalar_value_has_no_partition() {
        assert_eq!(partition_of("t", br#"{"u":"a"}"#), None);
        assert_eq!(partition_of("t", br#"{"t":null}"#), None);
        assert_eq!(partition_of("t", br#"{"t":["a"]}"#), None);
        assert_eq!(partition_of("o.t", br#"{"o":"x"}"#), None);
        assert_eq!(partition_of("t", b"not json"), None);
    }
}
