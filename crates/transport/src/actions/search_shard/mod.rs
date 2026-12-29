//! The forwarded shard search: `ForwardedSearchRequest` as the Java shell
//! writes it, read for the part of `SearchSourceBuilder` a Rust node can run.
//!
//! A search a Java reader refused as behind the shard's log goes to the
//! shard's owner, which holds the writes that are acknowledged and not yet
//! published. Java writes no length around a field of the source or a query,
//! so the request is read in field order and refused at the first item this
//! node cannot run; nothing after it is read.
//!
//! The source and query readers serve two wires: the shell's
//! `ForwardedSearchRequest` and stock 3.10.0's search shard phases
//! (`oss-stock-wire`, through [`Source::read`] and [`read_query`]), whose
//! recorded fixtures they must keep reading. Only the stock wire reads the
//! hit-shaping parts ([`hit_options`]); the forwarded search refuses them.

pub mod aggs;
mod aggs_answer;
pub mod aggs_geo;
pub mod aggs_histogram;
mod aggs_kind;
pub mod aggs_multi;
pub mod aggs_num_histogram;
pub mod aggs_percentiles;
pub mod aggs_pipeline;
pub mod aggs_range;
pub mod aggs_rare;
pub mod aggs_terms;
mod aggs_value;
pub mod hit_options;
mod query;
mod query_knn;
mod query_text;
mod response;
mod write;

pub use aggs::{AggAnswer, AggKind, AggRequest, AggValue};
pub use aggs_geo::GeoDistanceRequest;
pub use aggs_histogram::{DateHistogramAnswer, DateHistogramRequest, IntervalType, RoundingWire};
pub use aggs_multi::{MultiAnswer, MultiRequest, MultiTerm};
pub use aggs_num_histogram::{HistogramAnswer, HistogramEmpty, HistogramRequest};
pub use aggs_percentiles::PercentilesRequest;
pub use aggs_pipeline::{PipelineKind, PipelinePlace, PipelineRequest, SortField};
pub use aggs_range::{RangeAnswer, RangeAsk, RangeBucketAnswer, RangesRequest};
pub use aggs_rare::{FILTER_THRESHOLD, RareAnswer, RareKeys, RareRequest};
pub use aggs_terms::{Keys, Order, OrderSpec, SubAnswer, TermsAnswer, TermsRequest};
pub use hit_options::HitOptions;
pub use query::{Limits, Match, Node, Query, Value};
pub use query_knn::{Generic, Knn, ScriptScore};
pub use query_text::{Param, TextQuery};
pub use response::{Hit, MAX_BYTES, Response};

use crate::error::WireError;
use crate::stream::{Input, TaskId};

/// `internal:serverless/search/shard`.
pub const SEARCH_ACTION: &str = "internal:serverless/search/shard";

/// Why a request was not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The bytes are not a request.
    Wire(WireError),
    /// A field of the source, or a part of a query, this node does not run.
    Unsupported(&'static str),
    /// A query this node does not run, by its name.
    UnsupportedQuery(String),
    /// A limit passed.
    TooLarge(&'static str),
}

impl From<WireError> for Refusal {
    fn from(error: WireError) -> Self {
        Self::Wire(error)
    }
}

/// The part of `SearchSourceBuilder` a Rust node runs. Every other field is
/// at its default or the request is refused.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    /// The query, or none for match-all.
    pub query: Option<Node>,
    /// `from`, or -1 when the request did not set it.
    pub from: i32,
    /// `size`, or -1 when the request did not set it.
    pub size: i32,
    /// `min_score`.
    pub min_score: Option<f32>,
    /// `terminate_after`, 0 for none.
    pub terminate_after: i32,
    /// `timeout` in milliseconds.
    pub timeout_millis: Option<i64>,
    /// `track_total_hits` as a count, when the request set one.
    pub track_total_hits_up_to: Option<i32>,
    /// `_source` as `(fetch, includes, excludes)`, when the request set it.
    pub fetch_source: Option<(bool, Vec<String>, Vec<String>)>,
    /// The aggregations asked for, in request order.
    pub aggregations: Vec<aggs::AggRequest>,
    /// The pipeline aggregations asked for, which the coordinator runs, each
    /// with the aggregations that hold it.
    pub pipelines: Vec<aggs_pipeline::PipelinePlace>,
}

/// One shard's search, forwarded to its owner (`ForwardedSearchRequest`).
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// The parent task.
    pub parent: TaskId,
    /// The index name.
    pub index: String,
    /// The shard.
    pub shard: i32,
    /// The part of the source this node runs.
    pub source: Source,
    /// The incarnation the coordinator resolved, or `None` from an old one.
    pub index_uuid: Option<String>,
    /// The instant `now` means for the whole search, in epoch milliseconds.
    pub now_millis: i64,
}

/// How much a request may hold.
#[derive(Debug, Clone, Copy)]
pub struct Bounds {
    /// The most bytes of a request.
    pub bytes: usize,
    /// The query limits.
    pub query: Limits,
    /// The most `from` plus `size`.
    pub window: i64,
}

impl Bounds {
    /// The limits of the ADR: 1 MiB, nesting 16, 1,024 queries, a window of
    /// 10,000.
    pub const DEFAULT: Self = Self {
        bytes: 1 << 20,
        query: Limits {
            depth: 16,
            clauses: 1_024,
        },
        window: 10_000,
    };
}

fn none(input: &mut Input<'_>, what: &'static str) -> Result<(), Refusal> {
    if input.bool(what)? {
        return Err(Refusal::Unsupported(what));
    }
    Ok(())
}

/// An optional boolean (`writeOptionalBoolean`): 0, 1, or 2 for none. True is
/// refused for `what`.
fn not_true(input: &mut Input<'_>, what: &'static str) -> Result<(), Refusal> {
    match input.byte(what)? {
        0 | 2 => Ok(()),
        1 => Err(Refusal::Unsupported(what)),
        _ => Err(WireError::malformed(what, "an optional boolean is 0, 1 or 2").into()),
    }
}

/// Reads a source; `wide` reads the hit-shaping parts, which are otherwise
/// refused by name.
fn source(
    input: &mut Input<'_>,
    bounds: &Bounds,
    wide: bool,
) -> Result<(Source, HitOptions), Refusal> {
    let mut budget = query::Budget::new(bounds.query);
    let (aggregations, pipelines) = if input.bool("aggregations")? {
        aggs::read_with_pipelines(input)?
    } else {
        // ALLOC: empty.
        (Vec::new(), Vec::new())
    };
    not_true(input, "explain")?;
    let fetch_source = if input.bool("_source")? {
        let fetch = input.bool("_source fetch")?;
        let includes = input.string_array("_source includes")?;
        Some((fetch, includes, input.string_array("_source excludes")?))
    } else {
        None
    };
    let docvalue_fields = hit_options::part(
        input,
        wide,
        "docvalue_fields",
        &mut budget,
        hit_options::docvalue_fields,
    )?;
    let stored_fields = hit_options::part(
        input,
        wide,
        "stored_fields",
        &mut budget,
        hit_options::stored_fields,
    )?;
    let from = input.vint("from")?;
    let highlight = hit_options::part(
        input,
        wide,
        "highlight",
        &mut budget,
        hit_options::highlight,
    )?;
    if input.vint("indices_boost")? != 0 {
        return Err(Refusal::Unsupported("indices_boost"));
    }
    let min_score = if input.bool("min_score")? {
        Some(query::read_float(input, "min_score")?)
    } else {
        None
    };
    none(input, "post_filter")?;
    let query = if input.bool("query")? {
        Some(query::node(input, &mut budget)?)
    } else {
        None
    };
    none(input, "rescore")?;
    none(input, "script_fields")?;
    let size = input.vint("size")?;
    let sort = hit_options::part(input, wide, "sort", &mut budget, hit_options::sorts)?;
    none(input, "stats")?;
    none(input, "suggest")?;
    let terminate_after = input.vint("terminate_after")?;
    let timeout_millis = if input.bool("timeout")? {
        Some(time_value(input)?)
    } else {
        None
    };
    none(input, "track_scores")?;
    not_true(input, "version")?;
    not_true(input, "seq_no_primary_term")?;
    if input.vint("ext")? != 0 {
        return Err(Refusal::Unsupported("ext"));
    }
    none(input, "profile")?;
    none(input, "search_after")?;
    none(input, "slice")?;
    none(input, "collapse")?;
    let track_total_hits_up_to = if input.bool("track_total_hits")? {
        Some(input.int("track_total_hits")?)
    } else {
        None
    };
    none(input, "fields")?;
    none(input, "pit")?;
    none(input, "search_pipeline source")?;
    not_true(input, "include_named_queries_score")?;
    none(input, "derived fields object")?;
    none(input, "derived fields")?;
    if input.bool("search_pipeline")? {
        return Err(Refusal::Unsupported("search_pipeline"));
    }
    none(input, "verbose_pipeline")?;
    let window = i64::from(from.max(0)).saturating_add(i64::from(size.max(0)));
    if window > bounds.window {
        return Err(Refusal::TooLarge("from plus size"));
    }
    let options = HitOptions {
        docvalue_fields,
        stored_fields,
        highlight,
        sort,
    };
    let source = Source {
        query,
        from,
        size,
        min_score,
        terminate_after,
        timeout_millis,
        track_total_hits_up_to,
        fetch_source,
        aggregations,
        pipelines,
    };
    Ok((source, options))
}

/// `TimeValue`: a zigzag count and a `TimeUnit` ordinal, as milliseconds.
fn time_value(input: &mut Input<'_>) -> Result<i64, Refusal> {
    let count = input.zlong("timeout")?;
    let nanos_per: i128 = match input.byte("timeout unit")? {
        0 => 1,
        1 => 1_000,
        2 => 1_000_000,
        3 => 1_000_000_000,
        4 => 60 * 1_000_000_000,
        5 => 3_600 * 1_000_000_000,
        6 => 86_400 * 1_000_000_000,
        _ => return Err(WireError::malformed("timeout unit", "a TimeUnit ordinal").into()),
    };
    let millis = i128::from(count).saturating_mul(nanos_per) / 1_000_000;
    i64::try_from(millis).map_err(|_| Refusal::TooLarge("timeout"))
}

impl Source {
    /// Reads `SearchSourceBuilder(StreamInput)` for the part of the source a
    /// Rust node runs, as [`Request::read`] does inside a request.
    ///
    /// # Errors
    ///
    /// As [`Request::read`].
    pub fn read(input: &mut Input<'_>, bounds: &Bounds) -> Result<Self, Refusal> {
        source(input, bounds, false).map(|(source, _)| source)
    }

    /// As [`Self::read`], reading the hit-shaping parts (`sort`,
    /// `highlight`, `stored_fields`, `docvalue_fields`) rather than refusing
    /// them.
    ///
    /// # Errors
    ///
    /// As [`Request::read`], and for what [`hit_options`] does not read.
    pub fn read_with(
        input: &mut Input<'_>,
        bounds: &Bounds,
    ) -> Result<(Self, HitOptions), Refusal> {
        source(input, bounds, true)
    }
}

/// Reads one query builder as `readNamedWriteable(QueryBuilder.class)` does,
/// for the queries a Rust node runs.
///
/// # Errors
///
/// [`Refusal::UnsupportedQuery`] for a query this node does not run, by its
/// name, and [`Refusal::TooLarge`] past `limits`.
pub fn read_query(input: &mut Input<'_>, limits: Limits) -> Result<Node, Refusal> {
    query::node(input, &mut query::Budget::new(limits))
}

impl Request {
    /// Reads a request.
    ///
    /// # Errors
    ///
    /// [`Refusal`] for a request past `bounds`, one that holds a field or a
    /// query this node does not run (named, and nothing after it read), or
    /// bytes that are not a request.
    pub fn read(bytes: &[u8], bounds: &Bounds) -> Result<Self, Refusal> {
        if bytes.len() > bounds.bytes {
            return Err(Refusal::TooLarge("request bytes"));
        }
        let mut input = Input::new(bytes);
        let parent = TaskId::read(&mut input)?;
        let index = input.string("an index")?;
        let shard = input.vint("a shard")?;
        let (source, _) = source(&mut input, bounds, false)?;
        let index_uuid = input.optional_string("an index uuid")?;
        let now_millis = input.long("now")?;
        input.finish("a forwarded search request")?;
        Ok(Self {
            parent,
            index,
            shard,
            source,
            index_uuid,
            now_millis,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn millis(count: i64, unit: u8) -> Result<i64, Refusal> {
        let mut zigzag = u64::from_ne_bytes(count.to_ne_bytes()) << 1;
        if count < 0 {
            zigzag = !zigzag;
        }
        let mut bytes = Vec::new();
        loop {
            let low = u8::try_from(zigzag & 0x7f).unwrap();
            zigzag >>= 7;
            if zigzag == 0 {
                bytes.push(low);
                break;
            }
            bytes.push(low | 0x80);
        }
        bytes.push(unit);
        time_value(&mut Input::new(&bytes))
    }

    #[test]
    fn a_timeout_unit_scales_to_milliseconds() {
        assert_eq!(millis(5_000_000, 0).unwrap(), 5);
        assert_eq!(millis(5_000, 1).unwrap(), 5);
        assert_eq!(millis(5, 2).unwrap(), 5);
        assert_eq!(millis(5, 3).unwrap(), 5_000);
        assert_eq!(millis(5, 4).unwrap(), 300_000);
        assert_eq!(millis(5, 5).unwrap(), 18_000_000);
        assert_eq!(millis(5, 6).unwrap(), 432_000_000);
    }

    #[test]
    fn a_bad_unit_or_an_oversized_timeout_is_refused() {
        assert!(millis(5, 7).is_err());
        assert!(matches!(
            millis(i64::MAX / 2, 6),
            Err(Refusal::TooLarge("timeout"))
        ));
    }

    #[test]
    fn the_source_and_a_query_read_on_their_own() {
        let source = Source {
            query: None,
            from: -1,
            size: 3,
            min_score: None,
            terminate_after: 0,
            timeout_millis: None,
            track_total_hits_up_to: None,
            fetch_source: None,
            aggregations: Vec::new(),
            pipelines: Vec::new(),
        };
        let mut bytes = Vec::new();
        source
            .write(&mut crate::stream::Output::new(&mut bytes, 1 << 10))
            .unwrap();
        let mut input = Input::new(&bytes);
        assert_eq!(Source::read(&mut input, &Bounds::DEFAULT).unwrap(), source);
        input.finish("a source").unwrap();

        // `exists` on field "f", boost 1.0, no name.
        let mut query = vec![6];
        query.extend_from_slice(b"exists");
        query.extend_from_slice(&[0x3f, 0x80, 0, 0, 0, 1, b'f']);
        let node = read_query(&mut Input::new(&query), Bounds::DEFAULT.query).unwrap();
        assert_eq!(node.query, Query::Exists("f".into()));
        query[1] = b'x';
        assert!(matches!(
            read_query(&mut Input::new(&query), Bounds::DEFAULT.query),
            Err(Refusal::UnsupportedQuery(name)) if name == "xxists"
        ));
    }

    #[test]
    fn an_optional_boolean_refuses_only_true() {
        for (byte, refused) in [(0_u8, false), (1, true), (2, false)] {
            let got = not_true(&mut Input::new(&[byte]), "explain");
            assert_eq!(matches!(got, Err(Refusal::Unsupported("explain"))), refused);
            assert_eq!(got.is_ok(), !refused);
        }
        assert!(not_true(&mut Input::new(&[3]), "explain").is_err());
    }
}
