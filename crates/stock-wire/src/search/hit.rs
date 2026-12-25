//! `SearchHit` and `SearchHits`: the documents a fetch phase answers with,
//! and the inner hits a hit carries.
//!
//! Ported from 3.10.0's `server/src/main/java/org/opensearch/search/SearchHit.java`,
//! `.../search/SearchHits.java` and `.../search/SearchSortValues.java`: the
//! stream constructors and `writeTo`. Maps are kept in the order written;
//! stock reads them into hash maps (and sorts matched queries by name), so a
//! Java node may write the same hit back in another order.

use oss_transport::stream::{Input, Output};

use super::hit_parts::{Explanation, HighlightField, NestedIdentity, ShardTarget, deeper};
use super::sort::{SortField, SortValue};
use super::sort::{read_sort_fields, read_sort_values, write_sort_fields, write_sort_values};
use super::top_docs::TotalHits;
use super::wire::{preallocated, read_float, read_optional_text, write_float, write_optional_text};
use crate::{DocumentField, Error};

/// A hit's sort values (`SearchSortValues`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HitSortValues {
    /// As their formats print them.
    pub formatted: Vec<SortValue>,
    /// Raw.
    pub raw: Vec<SortValue>,
}

fn read_fields(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<Vec<(String, DocumentField)>, Error> {
    // An entry is at least its key and the field's name and value count.
    let count = input.count(3, what)?;
    // ALLOC: up to `PREALLOC` items up front, then only as items decode.
    let mut fields = preallocated(count);
    for _ in 0..count {
        let key = input.string(what)?;
        fields.push((key, DocumentField::read(input)?));
    }
    Ok(fields)
}

fn write_fields(out: &mut Output<'_>, fields: &[(String, DocumentField)]) -> Result<(), Error> {
    out.count(fields.len())?;
    for (key, field) in fields {
        out.string(key)?;
        field.write(out)?;
    }
    Ok(())
}

/// One hit.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    /// The score, `NaN` when none was computed.
    pub score: f32,
    /// The document id.
    pub id: Option<String>,
    /// Where a nested hit sits in its root document.
    pub nested: Option<NestedIdentity>,
    /// The version, -1 when not asked for.
    pub version: i64,
    /// The sequence number, -2 when not asked for.
    pub seq_no: i64,
    /// The primary term, 0 when not asked for.
    pub primary_term: i64,
    /// The `_source`, empty for none.
    pub source: Vec<u8>,
    /// The explanation, when asked for.
    pub explanation: Option<Explanation>,
    /// The fetched fields.
    pub document_fields: Vec<(String, DocumentField)>,
    /// The metadata fields (`_routing`, `_ignored`, ...).
    pub meta_fields: Vec<(String, DocumentField)>,
    /// The highlighted fields.
    pub highlight_fields: Vec<HighlightField>,
    /// The sort values.
    pub sort_values: HitSortValues,
    /// The named queries matched, each with its score (`NaN` for none).
    pub matched_queries: Vec<(String, f32)>,
    /// The shard the hit came from.
    pub shard: Option<ShardTarget>,
    /// The inner hits by name.
    pub inner_hits: Vec<(String, SearchHits)>,
}

impl SearchHit {
    /// A hit with stock's defaults (`new SearchHit(docId, id, ...)`): no
    /// score (`NaN`), version -1, sequence number -2 and primary term 0
    /// (not asked for), and nothing else.
    pub fn new(id: Option<String>) -> Self {
        Self {
            score: f32::NAN,
            id,
            nested: None,
            version: -1,
            seq_no: -2,
            primary_term: 0,
            source: Vec::new(),
            explanation: None,
            document_fields: Vec::new(),
            meta_fields: Vec::new(),
            highlight_fields: Vec::new(),
            sort_values: HitSortValues::default(),
            matched_queries: Vec::new(),
            shard: None,
            inner_hits: Vec::new(),
        }
    }

    /// `SearchHit(StreamInput)`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming a value this crate does not read; a
    /// wire error for bytes that break the encoding or nest too deep.
    pub fn read(input: &mut Input<'_>, depth: usize) -> Result<Self, Error> {
        let depth = deeper(depth, "a search hit")?;
        let score = read_float(input, "a hit score")?;
        let id = read_optional_text(input, "a hit id")?;
        let nested = if input.bool("a nested identity")? {
            Some(NestedIdentity::read(input, 0)?)
        } else {
            None
        };
        let version = input.long("a hit version")?;
        let seq_no = input.zlong("a hit seq no")?;
        let primary_term = input.vlong("a hit primary term")?;
        // ALLOC: the source's bytes, already present in the input.
        let source = input.bytes_reference("a hit source")?.to_vec();
        let explanation = if input.bool("an explanation")? {
            Some(Explanation::read(input, 0)?)
        } else {
            None
        };
        let document_fields = read_fields(input, "document fields")?;
        let meta_fields = read_fields(input, "meta fields")?;
        let count = input.count(2, "highlight fields")?;
        // ALLOC: up to `PREALLOC` items up front, then only as items decode.
        let mut highlight_fields = preallocated(count);
        for _ in 0..count {
            highlight_fields.push(HighlightField::read(input)?);
        }
        let formatted = read_sort_values(input)?;
        let raw = read_sort_values(input)?;
        let declared = input.count(0, "matched queries")?;
        let matched_queries = if declared > 0 {
            let count = input.count(5, "matched queries")?;
            if count != declared {
                return Err(Error::malformed(
                    "matched queries",
                    "the map's size differs from the count before it",
                ));
            }
            // ALLOC: up to `PREALLOC` items up front, then only as items decode.
            let mut matched = preallocated(count);
            for _ in 0..count {
                let name = input.string("a matched query")?;
                matched.push((name, read_float(input, "a matched query score")?));
            }
            matched
        } else {
            Vec::new()
        };
        let shard = if input.bool("a hit shard")? {
            Some(ShardTarget::read(input)?)
        } else {
            None
        };
        let count = input.count(2, "inner hits")?;
        // ALLOC: up to `PREALLOC` items up front, then only as items decode.
        let mut inner_hits = preallocated(count);
        for _ in 0..count {
            let name = input.string("an inner hits name")?;
            inner_hits.push((name, SearchHits::read_at(input, depth)?));
        }
        Ok(Self {
            score,
            id,
            nested,
            version,
            seq_no,
            primary_term,
            source,
            explanation,
            document_fields,
            meta_fields,
            highlight_fields,
            sort_values: HitSortValues { formatted, raw },
            matched_queries,
            shard,
            inner_hits,
        })
    }

    /// `SearchHit.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        write_float(out, self.score)?;
        write_optional_text(out, self.id.as_deref())?;
        match &self.nested {
            Some(nested) => {
                out.bool(true)?;
                nested.write(out)?;
            }
            None => out.bool(false)?,
        }
        out.long(self.version)?;
        out.zlong(self.seq_no)?;
        out.vlong(self.primary_term)?;
        out.bytes_reference(&self.source)?;
        match &self.explanation {
            Some(explanation) => {
                out.bool(true)?;
                explanation.write(out)?;
            }
            None => out.bool(false)?,
        }
        write_fields(out, &self.document_fields)?;
        write_fields(out, &self.meta_fields)?;
        out.count(self.highlight_fields.len())?;
        for field in &self.highlight_fields {
            field.write(out)?;
        }
        write_sort_values(out, &self.sort_values.formatted)?;
        write_sort_values(out, &self.sort_values.raw)?;
        out.count(self.matched_queries.len())?;
        if !self.matched_queries.is_empty() {
            out.count(self.matched_queries.len())?;
            for (name, score) in &self.matched_queries {
                out.string(name)?;
                write_float(out, *score)?;
            }
        }
        match &self.shard {
            Some(shard) => {
                out.bool(true)?;
                shard.write(out)?;
            }
            None => out.bool(false)?,
        }
        out.count(self.inner_hits.len())?;
        for (name, hits) in &self.inner_hits {
            out.string(name)?;
            hits.write(out)?;
        }
        Ok(())
    }
}

/// `SearchHits`: a page of hits, their total and best score, and the sort
/// and collapse they were found with.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHits {
    /// The total, none when `track_total_hits` is false.
    pub total: Option<TotalHits>,
    /// The best score, `NaN` when none was computed.
    pub max_score: f32,
    /// The hits.
    pub hits: Vec<SearchHit>,
    /// The sort, when the hits are sorted.
    pub sort_fields: Option<Vec<SortField>>,
    /// The collapse field.
    pub collapse_field: Option<String>,
    /// The collapse keys.
    pub collapse_values: Option<Vec<SortValue>>,
}

impl SearchHits {
    /// `SearchHits(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As [`SearchHit::read`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Self::read_at(input, 0)
    }

    /// As [`SearchHits::read`], with `depth` levels of nesting already
    /// spent by whatever holds these hits.
    pub(crate) fn read_at(input: &mut Input<'_>, depth: usize) -> Result<Self, Error> {
        let total = if input.bool("total hits")? {
            Some(TotalHits::read(input)?)
        } else {
            None
        };
        let max_score = read_float(input, "a max score")?;
        // A hit is at least 29 bytes: score, id, flags, version and counts.
        let count = input.count(29, "hits")?;
        // ALLOC: up to `PREALLOC` items up front, then only as items decode.
        let mut hits = preallocated(count);
        for _ in 0..count {
            hits.push(SearchHit::read(input, depth)?);
        }
        let sort_fields = if input.bool("sort fields")? {
            Some(read_sort_fields(input)?)
        } else {
            None
        };
        let collapse_field = input.optional_string("a collapse field")?;
        let collapse_values = if input.bool("collapse values")? {
            Some(read_sort_values(input)?)
        } else {
            None
        };
        Ok(Self {
            total,
            max_score,
            hits,
            sort_fields,
            collapse_field,
            collapse_values,
        })
    }

    /// `SearchHits.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        match &self.total {
            Some(total) => {
                out.bool(true)?;
                total.write(out)?;
            }
            None => out.bool(false)?,
        }
        write_float(out, self.max_score)?;
        out.count(self.hits.len())?;
        for hit in &self.hits {
            hit.write(out)?;
        }
        match &self.sort_fields {
            Some(fields) => {
                out.bool(true)?;
                write_sort_fields(out, fields)?;
            }
            None => out.bool(false)?,
        }
        out.optional_string(self.collapse_field.as_deref())?;
        match &self.collapse_values {
            Some(values) => {
                out.bool(true)?;
                write_sort_values(out, values)?;
            }
            None => out.bool(false)?,
        }
        Ok(())
    }
}
