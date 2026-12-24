//! `top_hits` results.
//!
//! Ported from `InternalTopHits` at 3.10.0: `from`, `size`, the shard's
//! `TopDocsAndMaxScore` (`Lucene.readTopDocs`) and its `SearchHits`. The
//! top docs and hits are the search module's codecs.

use oss_transport::stream::{Input, Output};

use crate::Error;
use crate::search::{SearchHits, TopDocs};

/// A `top_hits` result.
#[derive(Debug, Clone, PartialEq)]
pub struct TopHits {
    /// The requested `from`.
    pub from: i32,
    /// The requested `size`.
    pub size: i32,
    /// The best docs as the shard collected them, which the reduce merges.
    pub top_docs: TopDocs,
    /// The hits rendered for them.
    pub hits: SearchHits,
}

impl TopHits {
    pub(super) fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a top hits result";
        Ok(Self {
            from: input.vint(what)?,
            size: input.vint(what)?,
            top_docs: TopDocs::read(input)?,
            hits: SearchHits::read(input)?,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vint(self.from)?;
        out.vint(self.size)?;
        self.top_docs.write(out)?;
        self.hits.write(out)
    }
}
