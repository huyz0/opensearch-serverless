//! Aggregation results recorded from stock 3.10.0's own classes
//! (`fixtures/stock-wire/AggsWireRecordings.java`): each decodes and
//! re-encodes to the same bytes, typed values built here encode to the
//! recorded bytes, and no prefix or byte flip of any recording panics.

use oss_stock_wire::aggs::{
    AggResult, BucketOrder, Composite, CompositeBucket, DateEmptyBuckets, DateHistogram,
    DateHistogramBucket, Filters, FiltersBucket, GeoBounds, GeoCentroid, InternalAggregation,
    InternalAggregations, LongBounds, MappedTerms, MissingOrder, Range, RangeBucket, Rounding,
    SingleValue, Terms, TermsBucket, TermsHeader,
};
use oss_stock_wire::{DocValueFormat, GenericValue};
use oss_transport::stream::{Input, Output};

const RECORDINGS: &str = include_str!("fixtures/aggs-3.10.0.txt");

fn recordings() -> Vec<(&'static str, Vec<u8>)> {
    RECORDINGS
        .lines()
        .map(|line| {
            let (name, hex) = line.split_once(' ').expect("name hex");
            let bytes = hex
                .as_bytes()
                .chunks(2)
                .map(|pair| {
                    u8::from_str_radix(std::str::from_utf8(pair).expect("ascii"), 16).expect("hex")
                })
                .collect();
            (name, bytes)
        })
        .collect()
}

fn recording(name: &str) -> Vec<u8> {
    recordings()
        .into_iter()
        .find(|(n, _)| *n == name)
        .unwrap_or_else(|| panic!("no recording {name}"))
        .1
}

fn encode(aggs: &InternalAggregations) -> Vec<u8> {
    let mut buf = Vec::new();
    aggs.write(&mut Output::new(&mut buf, 1 << 20)).unwrap();
    buf
}

fn decode(bytes: &[u8]) -> InternalAggregations {
    let mut input = Input::new(bytes);
    let aggs = InternalAggregations::read(&mut input).unwrap();
    assert_eq!(input.remaining(), 0, "bytes left");
    aggs
}

fn date_format() -> DocValueFormat {
    DocValueFormat::DateTime {
        pattern: "strict_date_time_no_millis||strict_date_optional_time||epoch_millis".into(),
        print_pattern: Some("strict_date_optional_time".into()),
        zone: "Z".into(),
        resolution: 0,
    }
}

fn max_m() -> InternalAggregations {
    InternalAggregations::new(vec![InternalAggregation::new(
        "m",
        AggResult::Max(SingleValue {
            format: DocValueFormat::Raw,
            value: 4.0,
        }),
    )])
}

fn one(name: &str, result: AggResult) -> InternalAggregations {
    InternalAggregations::new(vec![InternalAggregation::new(name, result)])
}

#[test]
fn every_recording_decodes_and_re_encodes_to_the_same_bytes() {
    let all = recordings();
    assert_eq!(all.len(), 39);
    for (name, bytes) in all {
        let aggs = decode(&bytes);
        assert_eq!(encode(&aggs), bytes, "{name}");
    }
}

#[test]
fn every_ported_writeable_is_recorded() {
    let mut seen = std::collections::BTreeSet::new();
    fn walk(aggs: &InternalAggregations, seen: &mut std::collections::BTreeSet<&'static str>) {
        for agg in &aggs.aggregations {
            seen.insert(agg.result.writeable_name());
            match &agg.result {
                AggResult::Filter(b) | AggResult::Nested(b) | AggResult::Sampler(b) => {
                    walk(&b.aggregations, seen);
                }
                AggResult::Terms(Terms::String(t)) => {
                    t.buckets.iter().for_each(|b| walk(&b.aggregations, seen));
                }
                AggResult::DateHistogram(h) => {
                    h.buckets.iter().for_each(|b| walk(&b.aggregations, seen));
                }
                _ => {}
            }
        }
    }
    for (_, bytes) in recordings() {
        walk(&decode(&bytes), &mut seen);
    }
    let ported: std::collections::BTreeSet<_> =
        oss_stock_wire::aggs::PORTED.iter().copied().collect();
    assert_eq!(seen, ported);
}

#[test]
fn typed_metrics_and_metadata_encode_to_the_recorded_bytes() {
    let mut min = InternalAggregation::new(
        "lo",
        AggResult::Min(SingleValue {
            format: DocValueFormat::Raw,
            value: 1.5,
        }),
    );
    min.metadata = Some(GenericValue::Map {
        ordered: true,
        entries: vec![
            ("color".into(), GenericValue::String("blue".into())),
            ("rank".into(), GenericValue::Int(3)),
        ],
    });
    assert_eq!(
        encode(&InternalAggregations::new(vec![min])),
        recording("min.meta")
    );
    assert_eq!(
        encode(&one("c", AggResult::ValueCount(300))),
        recording("value_count")
    );
    assert_eq!(encode(&InternalAggregations::default()), recording("empty"));
}

#[test]
fn typed_terms_encode_to_the_recorded_bytes() {
    let terms = Terms::String(MappedTerms {
        header: TermsHeader {
            reduce_order: BucketOrder::CountDesc,
            order: BucketOrder::Compound(vec![
                BucketOrder::Aggregation {
                    path: "m".into(),
                    asc: false,
                },
                BucketOrder::KeyAsc,
            ]),
            required_size: 10,
            min_doc_count: 1,
        },
        doc_count_error: 3,
        format: DocValueFormat::Raw,
        shard_size: 25,
        show_term_doc_count_error: true,
        other_doc_count: 4,
        buckets: vec![
            TermsBucket {
                doc_count: 5,
                doc_count_error: 1,
                aggregations: max_m(),
                key: b"red".to_vec(),
            },
            TermsBucket {
                doc_count: 2,
                doc_count_error: 0,
                aggregations: InternalAggregations::default(),
                key: "blé".as_bytes().to_vec(),
            },
        ],
    });
    assert_eq!(
        encode(&one("tags", AggResult::Terms(terms))),
        recording("sterms")
    );
}

#[test]
fn typed_buckets_encode_to_the_recorded_bytes() {
    let filters = Filters {
        keyed: true,
        buckets: vec![
            FiltersBucket {
                key: Some("errors".into()),
                doc_count: 2,
                aggregations: max_m(),
            },
            FiltersBucket {
                key: Some("warnings".into()),
                doc_count: 0,
                aggregations: InternalAggregations::default(),
            },
        ],
    };
    assert_eq!(
        encode(&one("fs", AggResult::Filters(filters))),
        recording("filters.keyed")
    );

    let range = Range {
        format: DocValueFormat::Raw,
        keyed: false,
        buckets: vec![
            RangeBucket {
                key: "*-10.0".into(),
                from: f64::NEG_INFINITY,
                to: 10.0,
                doc_count: 3,
                aggregations: max_m(),
            },
            RangeBucket {
                key: "10.0-*".into(),
                from: 10.0,
                to: f64::INFINITY,
                doc_count: 0,
                aggregations: InternalAggregations::default(),
            },
        ],
    };
    assert_eq!(
        encode(&one("r", AggResult::Range(range))),
        recording("range")
    );

    let histogram = DateHistogram {
        order: BucketOrder::KeyAsc,
        min_doc_count: 0,
        empty_buckets: Some(DateEmptyBuckets {
            rounding: Rounding::TimeUnit {
                unit: 5,
                zone: "Z".into(),
            },
            aggregations: max_m(),
            bounds: Some(LongBounds {
                min: Some(1_700_000_000_000),
                max: None,
                min_as_str: Some("2023-11-14".into()),
                max_as_str: None,
            }),
        }),
        offset: 3_600_000,
        format: date_format(),
        keyed: false,
        buckets: vec![DateHistogramBucket {
            key: 1_700_000_000_000,
            doc_count: 4,
            aggregations: InternalAggregations::default(),
        }],
    };
    assert_eq!(
        encode(&one("dh", AggResult::DateHistogram(histogram))),
        recording("date_histogram.empty_buckets.0")
    );

    let key_red = vec![
        GenericValue::BytesRef(b"red".to_vec()),
        GenericValue::Long(1_700_000_000_000),
    ];
    let key_missing = vec![GenericValue::Null, GenericValue::Long(1_600_000_000_000)];
    let composite = Composite {
        size: 2,
        source_names: vec!["tag".into(), "year".into()],
        formats: vec![DocValueFormat::Raw, date_format()],
        reverse_muls: vec![1, -1],
        missing_orders: vec![MissingOrder::Default, MissingOrder::Last],
        buckets: vec![
            CompositeBucket {
                key: key_red,
                doc_count: 3,
                aggregations: max_m(),
            },
            CompositeBucket {
                key: key_missing.clone(),
                doc_count: 1,
                aggregations: InternalAggregations::default(),
            },
        ],
        after_key: Some(key_missing),
        early_terminated: false,
    };
    assert_eq!(
        encode(&one("comp", AggResult::Composite(composite))),
        recording("composite")
    );
}

#[test]
fn decoded_fields_are_the_recorded_ones() {
    let aggs = decode(&recording("nested.three_levels"));
    let AggResult::Terms(Terms::String(terms)) = &aggs.aggregations[0].result else {
        panic!("sterms");
    };
    let AggResult::DateHistogram(h) = &terms.buckets[0].aggregations.aggregations[0].result else {
        panic!("date_histogram");
    };
    let AggResult::Filter(f) = &h.buckets[0].aggregations.aggregations[0].result else {
        panic!("filter");
    };
    let AggResult::Avg(avg) = &f.aggregations.aggregations[0].result else {
        panic!("avg");
    };
    assert_eq!((avg.sum, avg.count), (6.0, 2));
    assert_eq!(aggs.aggregations[1].result, AggResult::ValueCount(2));

    let aggs = decode(&recording("ulterms"));
    let AggResult::Terms(Terms::UnsignedLong(t)) = &aggs.aggregations[0].result else {
        panic!("ulterms");
    };
    assert_eq!(t.buckets[0].key, "18446744073709551615");
    assert_eq!(t.format, DocValueFormat::UnsignedLong);

    let aggs = decode(&recording("date_histogram.empty_buckets.2"));
    let AggResult::DateHistogram(h) = &aggs.aggregations[0].result else {
        panic!("date_histogram");
    };
    assert_eq!(
        h.empty_buckets.as_ref().unwrap().rounding,
        Rounding::Offset {
            delegate: Box::new(Rounding::TimeUnit {
                unit: 4,
                zone: "Z".into()
            }),
            offset: 3_600_000,
        }
    );
}

fn first(name: &str) -> AggResult {
    decode(&recording(name)).aggregations.remove(0).result
}

/// Fields of one type side by side, which a swap in both the reader and
/// the writer would leave round-tripping: pinned to the values the
/// recorder passed.
#[test]
fn fields_of_one_type_are_in_java_order() {
    let AggResult::Stats(stats) = first("stats") else {
        panic!("stats");
    };
    // `new InternalStats(name, count 3, sum 1.0, min 5.0, max 9.0, ...)`.
    assert_eq!(
        (stats.count, stats.sum, stats.min, stats.max),
        (3, 1.0, 5.0, 9.0)
    );
    let AggResult::ExtendedStats(es) = first("extended_stats") else {
        panic!("extended_stats");
    };
    assert_eq!(
        (
            es.stats.sum,
            es.stats.min,
            es.stats.max,
            es.sum_of_sqrs,
            es.sigma
        ),
        (9.0, 1.0, 5.0, 35.0, 2.0)
    );
    let AggResult::WeightedAvg(wa) = first("weighted_avg") else {
        panic!("weighted_avg");
    };
    assert_eq!((wa.sum, wa.weight), (10.0, 4.0));
    assert_eq!(
        first("geo_centroid"),
        AggResult::GeoCentroid(GeoCentroid {
            count: 2,
            centroid: Some((48.85, 2.35)),
        })
    );
    assert_eq!(
        first("geo_bounds"),
        AggResult::GeoBounds(GeoBounds {
            top: 49.0,
            bottom: 48.0,
            pos_left: 2.0,
            pos_right: 3.0,
            neg_left: f64::INFINITY,
            neg_right: f64::NEG_INFINITY,
            wrap_longitude: true,
        })
    );
    let AggResult::Histogram(h) = first("histogram.empty_buckets") else {
        panic!("histogram");
    };
    let e = h.empty_buckets.unwrap();
    assert_eq!(
        (e.interval, e.offset, e.min_bound, e.max_bound),
        (10.0, 0.5, 0.0, 100.0)
    );
    let AggResult::Avg(avg) = first("avg.date") else {
        panic!("avg");
    };
    assert_eq!((avg.sum, avg.count), (3.0e12, 2));
}

#[test]
fn top_hits_carry_the_recorded_docs_and_hits() {
    use oss_stock_wire::search::{FieldDoc, ScoreDoc, SortValue, TopHits as Docs, TotalHits};

    let AggResult::TopHits(top) = first("top_hits.score") else {
        panic!("top_hits");
    };
    let five = TotalHits {
        value: 5,
        lower_bound: false,
    };
    assert_eq!((top.from, top.size), (0, 2));
    assert_eq!(top.top_docs.total, five);
    assert_eq!(top.top_docs.max_score, 2.5);
    assert_eq!(
        top.top_docs.hits,
        Docs::Scores(vec![
            ScoreDoc { doc: 3, score: 2.5 },
            ScoreDoc {
                doc: 7,
                score: 1.25
            },
        ])
    );
    assert_eq!(top.hits.total, Some(five));
    assert_eq!(top.hits.max_score, 2.5);
    let hits: Vec<_> = top
        .hits
        .hits
        .iter()
        .map(|hit| (hit.id.as_deref(), hit.score))
        .collect();
    assert_eq!(hits, [(Some("doc-3"), 2.5), (Some("doc-7"), 1.25)]);
    assert_eq!(top.hits.hits[0].source, br#"{"user":"kimchy"}"#);
    assert!(top.hits.hits[1].source.is_empty());

    let AggResult::Terms(Terms::String(terms)) = first("top_hits.sort") else {
        panic!("sterms");
    };
    let AggResult::TopHits(top) = &terms.buckets[0].aggregations.aggregations[0].result else {
        panic!("top_hits");
    };
    let nine = TotalHits {
        value: 9,
        lower_bound: true,
    };
    assert_eq!((top.from, top.size), (1, 1));
    assert_eq!(top.top_docs.total, nine);
    assert!(top.top_docs.max_score.is_nan());
    let Docs::Fields { fields, docs } = &top.top_docs.hits else {
        panic!("sorted top docs");
    };
    assert_eq!(fields.len(), 1);
    // `SortField.Type.LONG`, reversed.
    let field = &fields[0];
    assert_eq!(
        (field.field.as_deref(), field.sort_type, field.reverse),
        (Some("ts"), 5, true)
    );
    let [FieldDoc { fields: keys, doc }] = docs.as_slice() else {
        panic!("one field doc");
    };
    assert_eq!(
        (doc.doc, keys.as_slice()),
        (4, [SortValue::Long(10)].as_slice())
    );
    assert!(doc.score.is_nan());
    assert_eq!(top.hits.total, Some(nine));
    let [hit] = top.hits.hits.as_slice() else {
        panic!("one hit");
    };
    assert_eq!(hit.id.as_deref(), Some("doc-4"));
    assert!(hit.score.is_nan());
    assert_eq!(hit.sort_values.raw, [SortValue::Long(10)]);
    assert_eq!(top.hits.sort_fields.as_ref().map(Vec::len), Some(1));
}

#[test]
fn no_prefix_or_byte_flip_panics() {
    for (name, bytes) in recordings() {
        for end in 0..bytes.len() {
            assert!(
                InternalAggregations::read(&mut Input::new(&bytes[..end])).is_err(),
                "{name}: a prefix of {end} bytes decoded"
            );
        }
        for at in 0..bytes.len().min(64) {
            for flip in [0x01u8, 0x80, 0xFF] {
                let mut changed = bytes.clone();
                changed[at] ^= flip;
                let _ = InternalAggregations::read(&mut Input::new(&changed));
            }
        }
    }
}
