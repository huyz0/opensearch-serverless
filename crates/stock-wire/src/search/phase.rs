//! The smaller search shard messages: the fetch requests, the can-match
//! answer and the free-context request and answer.
//!
//! Ported from 3.10.0's `server/src/main/java/org/opensearch/search/fetch/ShardFetchRequest.java`,
//! `.../search/fetch/ShardFetchSearchRequest.java`,
//! `.../search/SearchService.java` (`CanMatchResponse`),
//! `.../search/sort/MinAndMax.java` and
//! `.../action/search/SearchTransportService.java`
//! (`ScrollFreeContextRequest`, `SearchFreeContextRequest`,
//! `SearchFreeContextResponse`): the stream constructors and `writeTo`.

use oss_transport::stream::{Input, Output, TaskId};

use super::context::{ContextId, OriginalIndices, RescoreDocIds};
use super::request::ShardSearchRequest;
use super::sort::SortValue;
use super::top_docs::{FieldDoc, ScoreDoc};
use super::wire::preallocated;
use crate::Error;

/// The last hit a scroll emitted, which a fetch continues after.
#[derive(Debug, Clone, PartialEq)]
pub enum LastEmittedDoc {
    /// Flag 1: a sorted hit.
    Field(FieldDoc),
    /// Flag 2: a hit by score.
    Score(ScoreDoc),
}

/// `ShardFetchRequest`: the docs to load from a reader context, for a
/// scroll's fetch phase (`[phase/fetch/id/scroll]`).
#[derive(Debug, Clone, PartialEq)]
pub struct ShardFetchRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The reader context.
    pub context: ContextId,
    /// The Lucene doc ids to load.
    pub doc_ids: Vec<i32>,
    /// The last hit emitted.
    pub last_emitted_doc: Option<LastEmittedDoc>,
}

impl ShardFetchRequest {
    /// `ShardFetchRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming a last-doc flag stock does not write.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let context = ContextId::read(input)?;
        let count = input.count(1, "doc ids")?;
        // ALLOC: up to `PREALLOC` items up front, then only as items decode.
        let mut doc_ids = preallocated(count);
        for _ in 0..count {
            doc_ids.push(input.vint("a doc id")?);
        }
        let last_emitted_doc = match input.byte("a last emitted doc")? {
            0 => None,
            1 => Some(LastEmittedDoc::Field(FieldDoc::read(input)?)),
            2 => Some(LastEmittedDoc::Score(ScoreDoc::read(input)?)),
            other => {
                return Err(Error::unsupported(
                    "a last emitted doc flag",
                    other.to_string(),
                ));
            }
        };
        Ok(Self {
            parent,
            context,
            doc_ids,
            last_emitted_doc,
        })
    }

    /// `ShardFetchRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        self.context.write(out)?;
        out.count(self.doc_ids.len())?;
        for id in &self.doc_ids {
            out.vint(*id)?;
        }
        match &self.last_emitted_doc {
            None => out.byte(0)?,
            Some(LastEmittedDoc::Field(doc)) => {
                out.byte(1)?;
                doc.write(out)?;
            }
            Some(LastEmittedDoc::Score(doc)) => {
                out.byte(2)?;
                doc.write(out)?;
            }
        }
        Ok(())
    }
}

/// `ShardFetchSearchRequest`: the fetch phase of a search
/// (`[phase/fetch/id]`).
#[derive(Debug, Clone, PartialEq)]
pub struct ShardFetchSearchRequest {
    /// The docs and the reader context.
    pub fetch: ShardFetchRequest,
    /// The indices the search named.
    pub original_indices: OriginalIndices,
    /// The query phase's request, when the coordinator sends it.
    pub request: Option<ShardSearchRequest>,
    /// The doc ids each rescorer rescored.
    pub rescore_doc_ids: RescoreDocIds,
}

impl ShardFetchSearchRequest {
    /// `ShardFetchSearchRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming aggregated DFS statistics, which a
    /// Rust node does not read, or what [`ShardSearchRequest::read`]
    /// refuses.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let fetch = ShardFetchRequest::read(input)?;
        let original_indices = OriginalIndices::read(input)?;
        let request = ShardSearchRequest::read_optional(input)?;
        let rescore_doc_ids = RescoreDocIds::read(input)?;
        if input.bool("aggregated dfs")? {
            return Err(Error::unsupported("a fetch request part", "aggregated_dfs"));
        }
        Ok(Self {
            fetch,
            original_indices,
            request,
            rescore_doc_ids,
        })
    }

    /// `ShardFetchSearchRequest.writeTo`, with no aggregated DFS
    /// statistics.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.fetch.write(out)?;
        self.original_indices.write(out)?;
        ShardSearchRequest::write_optional(self.request.as_ref(), out)?;
        self.rescore_doc_ids.write(out)?;
        out.bool(false)?;
        Ok(())
    }
}

/// `CanMatchResponse`: whether a shard can match, and the range of its
/// primary sort field when it knows one.
#[derive(Debug, Clone, PartialEq)]
pub struct CanMatchResponse {
    /// Whether the shard can match.
    pub can_match: bool,
    /// The estimated minimum and maximum of the primary sort field.
    pub min_max: Option<(SortValue, SortValue)>,
}

impl CanMatchResponse {
    /// `CanMatchResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As [`SortValue::read`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let can_match = input.bool("can match")?;
        let min_max = if input.bool("a min and max")? {
            let min = SortValue::read(input)?;
            Some((min, SortValue::read(input)?))
        } else {
            None
        };
        Ok(Self { can_match, min_max })
    }

    /// `CanMatchResponse.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.bool(self.can_match)?;
        match &self.min_max {
            Some((min, max)) => {
                out.bool(true)?;
                min.write(out)?;
                max.write(out)
            }
            None => {
                out.bool(false)?;
                Ok(())
            }
        }
    }
}

/// `ScrollFreeContextRequest` (`[free_context/scroll]`) and
/// `SearchFreeContextRequest` (`[free_context]`), which adds the original
/// indices.
#[derive(Debug, Clone, PartialEq)]
pub struct FreeContextRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The reader context to free.
    pub context: ContextId,
    /// The original indices: present for `[free_context]`, absent for
    /// `[free_context/scroll]`.
    pub original_indices: Option<OriginalIndices>,
}

impl FreeContextRequest {
    /// `ScrollFreeContextRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// A wire error for bytes that break the encoding.
    pub fn read_scroll(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let context = ContextId::read(input)?;
        Ok(Self {
            parent,
            context,
            original_indices: None,
        })
    }

    /// `SearchFreeContextRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As [`OriginalIndices::read`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let mut request = Self::read_scroll(input)?;
        request.original_indices = Some(OriginalIndices::read(input)?);
        Ok(request)
    }

    /// `writeTo` of the request's own class.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        self.context.write(out)?;
        match &self.original_indices {
            Some(indices) => indices.write(out),
            None => Ok(()),
        }
    }
}

/// `SearchFreeContextResponse`: whether the context was freed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FreeContextResponse {
    /// Whether a context was found and freed.
    pub freed: bool,
}

impl FreeContextResponse {
    /// `SearchFreeContextResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// A wire error for bytes that end early.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(Self {
            freed: input.bool("freed")?,
        })
    }

    /// `SearchFreeContextResponse.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.bool(self.freed)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_last_doc_flag_is_refused() {
        // Empty task id, context 0 "", no doc ids, flag 3.
        let mut bytes = vec![0];
        bytes.extend_from_slice(&[0; 8]);
        bytes.extend_from_slice(&[0, 0, 3]);
        assert_eq!(
            ShardFetchRequest::read(&mut Input::new(&bytes)).unwrap_err(),
            Error::unsupported("a last emitted doc flag", "3")
        );
    }
}
