//! `terms` results: `sterms`, `lterms`, `dterms`, `ulterms` and `umterms`.
//!
//! Ported from `InternalTerms`, `InternalMappedTerms`, `StringTerms`,
//! `LongTerms`, `DoubleTerms`, `UnsignedLongTerms` and `UnmappedTerms` at
//! 3.10.0. Every form starts with the header `InternalTerms.doWriteTo`
//! writes; the mapped forms follow it with `writeTermTypeInfoTo` and their
//! buckets, each bucket ending with its term.

use oss_transport::stream::{Input, Output};

use super::order::BucketOrder;
use super::wire::{read_count, read_double, write_double};
use super::{InternalAggregations, read_at, write_at};
use crate::search::wire::preallocated;
use crate::{DocValueFormat, Error};

/// A `terms` result, one variant a writeable.
#[derive(Debug, Clone, PartialEq)]
pub enum Terms {
    /// `sterms`: keyword and other byte terms.
    String(MappedTerms<Vec<u8>>),
    /// `lterms`: long terms (dates, booleans and integer types too).
    Long(MappedTerms<i64>),
    /// `dterms`: double terms.
    Double(MappedTerms<f64>),
    /// `ulterms`: unsigned long terms, each as `BigInteger.toString`.
    UnsignedLong(MappedTerms<String>),
    /// `umterms`: a field no shard maps; the header alone.
    Unmapped(TermsHeader),
}

/// The fields every terms result starts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermsHeader {
    /// The order the shard sorted by.
    pub reduce_order: BucketOrder,
    /// The requested order.
    pub order: BucketOrder,
    /// The requested `size` as written: 0 stands for `Integer.MAX_VALUE`.
    pub required_size: i32,
    /// The requested `min_doc_count`.
    pub min_doc_count: i64,
}

/// A mapped terms result with keys of type `K`.
#[derive(Debug, Clone, PartialEq)]
pub struct MappedTerms<K> {
    /// The shared header.
    pub header: TermsHeader,
    /// The upper bound of a missed term's count.
    pub doc_count_error: i64,
    /// How keys render.
    pub format: DocValueFormat,
    /// The shard size as written: 0 stands for `Integer.MAX_VALUE`.
    pub shard_size: i32,
    /// The request's `show_term_doc_count_error`: whether each bucket
    /// carries its error.
    pub show_term_doc_count_error: bool,
    /// Documents in buckets not returned.
    pub other_doc_count: i64,
    /// The buckets, in the order written.
    pub buckets: Vec<TermsBucket<K>>,
}

/// One terms bucket.
#[derive(Debug, Clone, PartialEq)]
pub struct TermsBucket<K> {
    /// The documents in the bucket.
    pub doc_count: i64,
    /// Its count's error bound; on the wire only when the result shows
    /// errors, and -1 otherwise as Java reads it.
    pub doc_count_error: i64,
    /// The sub-aggregations.
    pub aggregations: InternalAggregations,
    /// The term.
    pub key: K,
}

impl Terms {
    /// The writeable name.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::String(_) => "sterms",
            Self::Long(_) => "lterms",
            Self::Double(_) => "dterms",
            Self::UnsignedLong(_) => "ulterms",
            Self::Unmapped(_) => "umterms",
        }
    }

    pub(super) fn read(name: &str, input: &mut Input<'_>, depth: usize) -> Result<Self, Error> {
        let header = TermsHeader::read(input)?;
        Ok(match name {
            "sterms" => Self::String(MappedTerms::read(header, input, depth, |i| {
                Ok(i.bytes_reference("a string term")?.to_vec())
            })?),
            "lterms" => Self::Long(MappedTerms::read(header, input, depth, |i| {
                Ok(i.long("a long term")?)
            })?),
            "dterms" => Self::Double(MappedTerms::read(header, input, depth, |i| {
                read_double(i, "a double term")
            })?),
            "ulterms" => Self::UnsignedLong(MappedTerms::read(header, input, depth, |i| {
                Ok(i.string("an unsigned long term")?)
            })?),
            _ => Self::Unmapped(header),
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>, depth: usize) -> Result<(), Error> {
        match self {
            Self::String(t) => t.write(out, depth, |o, k| Ok(o.bytes_reference(k)?)),
            Self::Long(t) => t.write(out, depth, |o, k| Ok(o.long(*k)?)),
            Self::Double(t) => t.write(out, depth, |o, k| write_double(o, *k)),
            Self::UnsignedLong(t) => t.write(out, depth, |o, k| Ok(o.string(k)?)),
            Self::Unmapped(h) => h.write(out),
        }
    }
}

impl TermsHeader {
    fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(Self {
            reduce_order: BucketOrder::read(input)?,
            order: BucketOrder::read(input)?,
            required_size: input.vint("a terms size")?,
            min_doc_count: read_count(input, "a terms min doc count")?,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.reduce_order.write(out)?;
        self.order.write(out)?;
        out.vint(self.required_size)?;
        out.vlong(self.min_doc_count)?;
        Ok(())
    }
}

impl<K> MappedTerms<K> {
    fn read(
        header: TermsHeader,
        input: &mut Input<'_>,
        depth: usize,
        key: impl Fn(&mut Input<'_>) -> Result<K, Error>,
    ) -> Result<Self, Error> {
        let what = "a terms result";
        let doc_count_error = input.zlong(what)?;
        let format = DocValueFormat::read(input)?;
        let shard_size = input.vint(what)?;
        let show = input.bool(what)?;
        let other_doc_count = read_count(input, what)?;
        // ALLOC: each bucket takes at least 3 bytes (count, sub-aggregation count, term); the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`). A string term's bytes are bounded by the bytes left (`bytes_reference`).
        let count = input.count(3, what)?;
        let mut buckets = preallocated(count);
        for _ in 0..count {
            let doc_count = read_count(input, what)?;
            let doc_count_error = if show { input.long(what)? } else { -1 };
            let aggregations = read_at(input, depth.saturating_add(1))?;
            buckets.push(TermsBucket {
                doc_count,
                doc_count_error,
                aggregations,
                key: key(input)?,
            });
        }
        Ok(Self {
            header,
            doc_count_error,
            format,
            shard_size,
            show_term_doc_count_error: show,
            other_doc_count,
            buckets,
        })
    }

    fn write(
        &self,
        out: &mut Output<'_>,
        depth: usize,
        key: impl Fn(&mut Output<'_>, &K) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.header.write(out)?;
        out.zlong(self.doc_count_error)?;
        self.format.write(out)?;
        out.vint(self.shard_size)?;
        out.bool(self.show_term_doc_count_error)?;
        out.vlong(self.other_doc_count)?;
        out.count(self.buckets.len())?;
        for b in &self.buckets {
            out.vlong(b.doc_count)?;
            if self.show_term_doc_count_error {
                out.long(b.doc_count_error)?;
            }
            write_at(&b.aggregations, out, depth.saturating_add(1))?;
            key(out, &b.key)?;
        }
        Ok(())
    }
}
