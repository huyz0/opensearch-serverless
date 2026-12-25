//! Refusals and bounds of the aggregation results; the recordings are
//! replayed in `tests/aggs.rs`.

use oss_transport::WireError;
use oss_transport::stream::{Input, Output};

use super::*;
use crate::{DocValueFormat, Error};

fn encode(aggs: &InternalAggregations) -> Result<Vec<u8>, Error> {
    let mut buf = Vec::new();
    aggs.write(&mut Output::new(&mut buf, 1 << 20))?;
    Ok(buf)
}

fn one(result: AggResult) -> InternalAggregations {
    InternalAggregations::new(vec![InternalAggregation::new("a", result)])
}

fn header(writeable: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut out = Output::new(&mut buf, 1 << 16);
    out.count(1).unwrap();
    out.string(writeable).unwrap();
    out.string("a").unwrap();
    out.byte(0xFF).unwrap();
    buf
}

#[test]
fn a_writeable_not_ported_is_refused_by_name() {
    for name in [
        "adjacency_matrix",
        "scripted_metric",
        "hdr_percentiles",
        "my_plugin_agg",
    ] {
        let mut bytes = header(name);
        bytes.extend_from_slice(&[0; 16]);
        assert_eq!(
            InternalAggregations::read(&mut Input::new(&bytes)).unwrap_err(),
            Error::unsupported("an aggregation result", name),
        );
    }
}

#[test]
fn every_ported_name_has_a_reader() {
    for name in PORTED {
        // An empty body is truncated for every reader, never refused by name.
        let err = InternalAggregations::read(&mut Input::new(&header(name))).unwrap_err();
        assert!(matches!(err, Error::Wire(_)), "{name}: {err:?}");
    }
}

#[test]
fn metadata_must_be_a_map() {
    let mut bytes = header("value_count");
    let at = bytes.len() - 1;
    bytes[at] = 1; // an int, not a map
    bytes.extend_from_slice(&[0, 0, 0, 7, 3]);
    assert!(matches!(
        InternalAggregations::read(&mut Input::new(&bytes)).unwrap_err(),
        Error::Wire(_)
    ));
    let mut agg = InternalAggregation::new("a", AggResult::ValueCount(3));
    agg.metadata = Some(crate::GenericValue::Int(1));
    assert!(encode(&InternalAggregations::new(vec![agg])).is_err());
}

fn filter_chain(levels: usize) -> InternalAggregations {
    let mut aggs = InternalAggregations::default();
    for _ in 0..levels {
        aggs = one(AggResult::Filter(SingleBucket {
            doc_count: 1,
            aggregations: aggs,
        }));
    }
    aggs
}

#[test]
fn results_nest_to_the_bound_and_no_deeper() {
    // A chain of n filters is n + 1 lists of results.
    let ok = filter_chain(MAX_DEPTH - 1);
    let bytes = encode(&ok).unwrap();
    assert_eq!(
        InternalAggregations::read(&mut Input::new(&bytes)).unwrap(),
        ok
    );
    assert!(encode(&filter_chain(MAX_DEPTH)).is_err());
    // One filter around those bytes is a level deeper than Rust writes.
    let mut deep = header("filter");
    deep.push(1);
    deep.extend_from_slice(&bytes);
    assert!(matches!(
        InternalAggregations::read(&mut Input::new(&deep)).unwrap_err(),
        Error::Wire(_)
    ));
}

#[test]
fn a_cardinality_sketch_is_bounded_by_its_precision() {
    let mut bytes = header("cardinality");
    DocValueFormat::Raw
        .write(&mut Output::new(&mut bytes, 1 << 16))
        .unwrap();
    let base = bytes.len();
    for precision in [3u8, 19] {
        bytes.truncate(base);
        bytes.extend_from_slice(&[1, precision, 1]);
        assert!(matches!(
            InternalAggregations::read(&mut Input::new(&bytes)).unwrap_err(),
            Error::Wire(_)
        ));
    }
    // A linear count larger than the bytes left is refused before allocating.
    bytes.truncate(base);
    bytes.extend_from_slice(&[1, 14, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0x07]);
    assert!(matches!(
        InternalAggregations::read(&mut Input::new(&bytes)).unwrap_err(),
        Error::Wire(_)
    ));
    let wrong = one(AggResult::Cardinality(Cardinality {
        format: DocValueFormat::Raw,
        counts: Some(HyperLogLog::Registers {
            precision: 4,
            run_lens: vec![0; 15],
        }),
    }));
    assert!(encode(&wrong).is_err());
    let linear = one(AggResult::Cardinality(Cardinality {
        format: DocValueFormat::Raw,
        counts: Some(HyperLogLog::Linear {
            precision: 19,
            hashes: vec![1],
        }),
    }));
    assert!(encode(&linear).is_err());
}

fn histogram(min_doc_count: i64, empty: bool) -> AggResult {
    AggResult::Histogram(Histogram {
        order: BucketOrder::KeyAsc,
        min_doc_count,
        empty_buckets: empty.then(|| HistogramEmptyBuckets {
            interval: 1.0,
            offset: 0.0,
            min_bound: 0.0,
            max_bound: 1.0,
            aggregations: InternalAggregations::default(),
        }),
        format: DocValueFormat::Raw,
        keyed: false,
        buckets: Vec::new(),
    })
}

fn date_histogram(min_doc_count: i64, rounding: Option<Rounding>) -> AggResult {
    AggResult::DateHistogram(DateHistogram {
        order: BucketOrder::KeyAsc,
        min_doc_count,
        empty_buckets: rounding.map(|rounding| DateEmptyBuckets {
            rounding,
            aggregations: InternalAggregations::default(),
            bounds: None,
        }),
        offset: 0,
        format: DocValueFormat::Raw,
        keyed: false,
        buckets: Vec::new(),
    })
}

#[test]
fn empty_bucket_info_must_match_min_doc_count() {
    assert!(encode(&one(histogram(0, false))).is_err());
    assert!(encode(&one(histogram(1, true))).is_err());
    let utc = Rounding::TimeUnit {
        unit: 5,
        zone: "Z".into(),
    };
    assert!(encode(&one(date_histogram(0, None))).is_err());
    assert!(encode(&one(date_histogram(1, Some(utc.clone())))).is_err());
    for ok in [
        histogram(0, true),
        histogram(1, false),
        date_histogram(0, Some(utc)),
    ] {
        let bytes = encode(&one(ok.clone())).unwrap();
        assert_eq!(
            InternalAggregations::read(&mut Input::new(&bytes)).unwrap(),
            one(ok)
        );
    }
}

#[test]
fn roundings_refuse_what_java_never_writes() {
    let read = |bytes: &[u8]| Rounding::read(&mut Input::new(bytes));
    assert_eq!(
        read(&[4]).unwrap_err(),
        Error::unsupported("a rounding", "4")
    );
    assert!(matches!(
        read(&[1, 9, 1, b'Z']).unwrap_err(),
        Error::Wire(_)
    ));
    assert_eq!(
        read(&[3, 3, 1, 5, 1, b'Z', 2, 2]).unwrap_err(),
        Error::unsupported("a rounding", "a nested offset rounding")
    );
    let nested = Rounding::Offset {
        delegate: Box::new(Rounding::Offset {
            delegate: Box::new(Rounding::TimeInterval {
                interval: 1,
                zone: "Z".into(),
            }),
            offset: 1,
        }),
        offset: 1,
    };
    assert!(nested.write(&mut Output::new(&mut Vec::new(), 64)).is_err());
    assert!(matches!(
        read(&[2, 0, 1, b'Z']).unwrap_err(),
        Error::Wire(_)
    ));
    for wrong in [
        Rounding::TimeUnit {
            unit: 9,
            zone: "Z".into(),
        },
        Rounding::TimeInterval {
            interval: 0,
            zone: "Z".into(),
        },
    ] {
        assert!(wrong.write(&mut Output::new(&mut Vec::new(), 64)).is_err());
    }
    let ok = Rounding::Offset {
        delegate: Box::new(Rounding::TimeUnit {
            unit: 4,
            zone: "UTC".into(),
        }),
        offset: -3_600_000,
    };
    let mut buf = Vec::new();
    ok.write(&mut Output::new(&mut buf, 64)).unwrap();
    assert_eq!(read(&buf).unwrap(), ok);
}

fn composite(formats: usize) -> AggResult {
    AggResult::Composite(Composite {
        size: 10,
        source_names: vec!["a".into()],
        formats: vec![DocValueFormat::Raw; formats],
        reverse_muls: vec![1],
        missing_orders: vec![MissingOrder::First],
        buckets: Vec::new(),
        after_key: None,
        early_terminated: false,
    })
}

#[test]
fn composite_refuses_an_unknown_missing_order_and_unmatched_formats() {
    assert!(encode(&one(composite(2))).is_err());
    let mut bytes = encode(&one(composite(1))).unwrap();
    // The missing order is the byte before the bucket count, after-key flag and early flag.
    let at = bytes.len() - 4;
    assert_eq!(bytes[at], 0);
    bytes[at] = 3;
    assert_eq!(
        InternalAggregations::read(&mut Input::new(&bytes)).unwrap_err(),
        Error::unsupported("a missing order", "3")
    );
}

#[test]
fn an_unknown_terms_order_is_refused() {
    let mut bytes = header("lterms");
    bytes.push(9);
    assert_eq!(
        InternalAggregations::read(&mut Input::new(&bytes)).unwrap_err(),
        Error::unsupported("a bucket order", "9")
    );
}

fn inner_hits_chain(levels: usize) -> crate::search::SearchHits {
    let mut hits = crate::search::SearchHits {
        total: None,
        max_score: f32::NAN,
        hits: Vec::new(),
        sort_fields: None,
        collapse_field: None,
        collapse_values: None,
    };
    for _ in 0..levels {
        let mut hit = crate::search::SearchHit::new(Some("d".into()));
        hit.inner_hits = vec![("i".into(), hits)];
        hits = crate::search::SearchHits {
            total: None,
            max_score: f32::NAN,
            hits: vec![hit],
            sort_fields: None,
            collapse_field: None,
            collapse_values: None,
        };
    }
    hits
}

/// `top_hits` in the deepest result list a reader accepts, its hits nested
/// `hit_levels` deep, encoded.
fn top_hits_under_the_deepest_results(hit_levels: usize) -> Vec<u8> {
    let mut aggs = one(AggResult::TopHits(Box::new(TopHits {
        from: 0,
        size: 1,
        top_docs: crate::search::TopDocs {
            total: crate::search::TotalHits {
                value: 1,
                lower_bound: false,
            },
            max_score: 1.0,
            hits: crate::search::TopHits::Scores(Vec::new()),
        },
        hits: inner_hits_chain(hit_levels),
    })));
    for _ in 0..MAX_DEPTH - 1 {
        aggs = one(AggResult::Filter(SingleBucket {
            doc_count: 1,
            aggregations: aggs,
        }));
    }
    encode(&aggs).unwrap()
}

/// The transport's 256 KiB channel stack in an optimised build. Unoptimised
/// frames are about three times larger: the deepest decode needs about
/// 600 KiB there.
const CHANNEL_STACK: usize = if cfg!(debug_assertions) { 1024 } else { 256 } * 1024;

/// Decodes and re-encodes `bytes` on a thread with [`CHANNEL_STACK`].
fn decode_on_a_channel_stack(bytes: Vec<u8>) -> Result<Vec<u8>, Error> {
    std::thread::Builder::new()
        .stack_size(CHANNEL_STACK)
        .spawn(move || {
            let aggs = InternalAggregations::read(&mut Input::new(&bytes))?;
            encode(&aggs)
        })
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn hits_under_results_share_the_results_nesting_budget() {
    // The deepest list is at depth MAX_DEPTH - 1, which leaves one hit level.
    let bytes = top_hits_under_the_deepest_results(1);
    assert_eq!(decode_on_a_channel_stack(bytes.clone()).unwrap(), bytes);
    let err = decode_on_a_channel_stack(top_hits_under_the_deepest_results(2)).unwrap_err();
    assert!(
        matches!(
            err,
            Error::Wire(WireError::TooLarge {
                what: "a search hit",
                ..
            })
        ),
        "{err:?}"
    );
}
