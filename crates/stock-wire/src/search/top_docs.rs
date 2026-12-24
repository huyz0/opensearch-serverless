//! A shard's top docs as stock's `Lucene` helper writes them: the total,
//! the best score and the hits by score, sorted or collapsed.
//!
//! Ported from `server/src/main/java/org/opensearch/common/lucene/Lucene.java`
//! at 3.10.0: `readTotalHits`/`writeTotalHits`, `readScoreDoc`/`writeScoreDoc`,
//! `readFieldDoc`/`writeFieldDoc` and `readTopDocs`/`writeTopDocs`.

use oss_transport::stream::{Input, Output};

use super::sort::{
    SortField, SortValue, read_sort_fields, read_sort_values, write_sort_fields, write_sort_values,
};
use super::wire::{preallocated, read_enum, read_float, write_float};
use crate::Error;

/// Lucene's `TotalHits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TotalHits {
    /// The count.
    pub value: i64,
    /// Whether the count is a lower bound (`GREATER_THAN_OR_EQUAL_TO`).
    pub lower_bound: bool,
}

impl TotalHits {
    /// `Lucene.readTotalHits`: a vlong, then the relation's ordinal.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a relation past the two Lucene has.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let value = input.vlong("total hits")?;
        let lower_bound = read_enum(input, 2, "a total hits relation")? == 1;
        Ok(Self { value, lower_bound })
    }

    /// `Lucene.writeTotalHits`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vlong(self.value)?;
        out.vint(i32::from(self.lower_bound))?;
        Ok(())
    }
}

/// A hit of a shard's top docs: its Lucene doc id and score.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScoreDoc {
    /// The doc id inside the shard's reader.
    pub doc: i32,
    /// The score.
    pub score: f32,
}

impl ScoreDoc {
    /// `Lucene.readScoreDoc`.
    ///
    /// # Errors
    ///
    /// A wire error for bytes that end early.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let doc = input.vint("a doc id")?;
        let score = read_float(input, "a score")?;
        Ok(Self { doc, score })
    }

    /// `Lucene.writeScoreDoc`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vint(self.doc)?;
        write_float(out, self.score)
    }
}

/// A hit of a sorted search: its sort keys, doc id and score.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldDoc {
    /// The sort keys, one a sort field.
    pub fields: Vec<SortValue>,
    /// The doc id and score.
    pub doc: ScoreDoc,
}

impl FieldDoc {
    /// `Lucene.readFieldDoc`.
    ///
    /// # Errors
    ///
    /// As [`SortValue::read`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let fields = read_sort_values(input)?;
        let doc = ScoreDoc::read(input)?;
        Ok(Self { fields, doc })
    }

    /// `Lucene.writeFieldDoc`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        write_sort_values(out, &self.fields)?;
        self.doc.write(out)
    }
}

/// The hits of a shard's top docs, by the kind stock writes.
#[derive(Debug, Clone, PartialEq)]
pub enum TopHits {
    /// Type 0: hits by score.
    Scores(Vec<ScoreDoc>),
    /// Type 1: sorted hits (`TopFieldDocs`).
    Fields {
        /// The sort.
        fields: Vec<SortField>,
        /// The hits.
        docs: Vec<FieldDoc>,
    },
    /// Type 2: collapsed hits (`CollapseTopFieldDocs`), each with its
    /// collapse key.
    Collapse {
        /// The collapse field.
        field: String,
        /// The sort.
        fields: Vec<SortField>,
        /// The hits, each with its collapse key.
        docs: Vec<(FieldDoc, SortValue)>,
    },
}

/// `TopDocsAndMaxScore`: a shard's best hits, their total and best score.
#[derive(Debug, Clone, PartialEq)]
pub struct TopDocs {
    /// The total.
    pub total: TotalHits,
    /// The best score, `NaN` when none was computed.
    pub max_score: f32,
    /// The hits.
    pub hits: TopHits,
}

impl TopDocs {
    /// `Lucene.readTopDocs`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a kind byte past the three stock writes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let kind = input.byte("a top docs kind")?;
        if kind > 2 {
            return Err(Error::unsupported("a top docs kind", kind.to_string()));
        }
        let total = TotalHits::read(input)?;
        let max_score = read_float(input, "a max score")?;
        let hits = match kind {
            0 => {
                let count = input.count(5, "score docs")?;
                // ALLOC: up to `PREALLOC` items up front, then only as items decode.
                let mut docs = preallocated(count);
                for _ in 0..count {
                    docs.push(ScoreDoc::read(input)?);
                }
                TopHits::Scores(docs)
            }
            1 => {
                let fields = read_sort_fields(input)?;
                let count = input.count(6, "field docs")?;
                // ALLOC: up to `PREALLOC` items up front, then only as items decode.
                let mut docs = preallocated(count);
                for _ in 0..count {
                    docs.push(FieldDoc::read(input)?);
                }
                TopHits::Fields { fields, docs }
            }
            _ => {
                let field = input.string("a collapse field")?;
                let fields = read_sort_fields(input)?;
                let count = input.count(7, "collapsed docs")?;
                // ALLOC: up to `PREALLOC` items up front, then only as items decode.
                let mut docs = preallocated(count);
                for _ in 0..count {
                    let doc = FieldDoc::read(input)?;
                    docs.push((doc, SortValue::read(input)?));
                }
                TopHits::Collapse {
                    field,
                    fields,
                    docs,
                }
            }
        };
        Ok(Self {
            total,
            max_score,
            hits,
        })
    }

    /// `Lucene.writeTopDocs`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.byte(match self.hits {
            TopHits::Scores(_) => 0,
            TopHits::Fields { .. } => 1,
            TopHits::Collapse { .. } => 2,
        })?;
        self.total.write(out)?;
        write_float(out, self.max_score)?;
        match &self.hits {
            TopHits::Scores(docs) => {
                out.count(docs.len())?;
                for doc in docs {
                    doc.write(out)?;
                }
            }
            TopHits::Fields { fields, docs } => {
                write_sort_fields(out, fields)?;
                out.count(docs.len())?;
                for doc in docs {
                    doc.write(out)?;
                }
            }
            TopHits::Collapse {
                field,
                fields,
                docs,
            } => {
                out.string(field)?;
                write_sort_fields(out, fields)?;
                out.count(docs.len())?;
                for (doc, key) in docs {
                    doc.write(out)?;
                    key.write(out)?;
                }
            }
        }
        Ok(())
    }
}
