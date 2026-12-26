//! A numeric `histogram` from a shard search as the search source the
//! reader parses.

use oss_reader::aggs::bucket::histogram::HistogramOrder;
use oss_transport::actions::search_shard::{
    AggKind, AggRequest, Bounds, HistogramRequest, Order, OrderSpec, Request,
};

use super::convert::search_source;

const FIXTURES: &str = include_str!("../../../../fixtures/search-shard/java-3.10.0.txt");

fn read(name: &str) -> oss_transport::actions::search_shard::Source {
    let hex = FIXTURES
        .lines()
        .find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix(' ')))
        .expect("a fixture");
    let bytes: Vec<u8> = hex
        .as_bytes()
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).expect("ascii"), 16).expect("hex"))
        .collect();
    Request::read(&bytes, &Bounds::DEFAULT)
        .expect("a request")
        .source
}

fn leaf(name: &str, kind: AggKind) -> AggRequest {
    AggRequest {
        name: name.to_owned(),
        kind,
        field: "n".to_owned(),
        precision_threshold: None,
        percentiles: None,
        terms: None,
        histogram: None,
        numeric_histogram: None,
        ranges: None,
        geo: None,
        rare: None,
        multi: None,
        wrap_longitude: true,
        subs: Vec::new(),
    }
}

fn ask(h: HistogramRequest) -> AggRequest {
    let mut a = leaf("h", AggKind::Histogram);
    a.numeric_histogram = Some(h);
    a.subs = vec![leaf("hi", AggKind::Max)];
    a
}

#[test]
fn a_histogram_s_options_bounds_and_sub_aggregations_reach_the_source() {
    let mut with = read("request.match_all");
    with.aggregations = vec![ask(HistogramRequest {
        order: OrderSpec {
            compound: true,
            items: vec![Order::CountDesc, Order::KeyAsc],
        },
        keyed: true,
        min_doc_count: 2,
        interval: 2.5,
        offset: 1.25,
        extended_bounds: Some((Some(-10.0), None)),
        hard_bounds: Some((None, Some(40.0))),
    })];
    let s = search_source(&with).expect("a search source");
    let h = s.aggs[0].histogram.as_ref().expect("a histogram");
    assert_eq!((h.interval, h.offset, h.keyed), (2.5, 1.25, true));
    assert_eq!(h.min_doc_count, 2);
    assert_eq!(h.order, HistogramOrder::CountDesc);
    assert_eq!(h.extended_bounds, Some((Some(-10.0), None)));
    assert_eq!(h.hard_bounds, (None, Some(40.0)));
    assert_eq!(s.aggs[0].subs.len(), 1);
}

#[test]
fn a_histogram_with_defaults_reaches_the_source_unchanged() {
    let mut with = read("request.match_all");
    with.aggregations = vec![ask(HistogramRequest {
        order: OrderSpec {
            compound: false,
            items: vec![Order::KeyAsc],
        },
        keyed: false,
        min_doc_count: 0,
        interval: 10.0,
        offset: 0.0,
        extended_bounds: None,
        hard_bounds: None,
    })];
    let s = search_source(&with).expect("a search source");
    let h = s.aggs[0].histogram.as_ref().expect("a histogram");
    assert_eq!(h.order, HistogramOrder::KeyAsc);
    assert_eq!(h.extended_bounds, None);
    assert_eq!(h.hard_bounds, (None, None));
}

#[test]
fn a_histogram_interval_json_cannot_hold_is_refused() {
    let mut with = read("request.match_all");
    let mut h = HistogramRequest {
        order: OrderSpec {
            compound: false,
            items: vec![Order::KeyAsc],
        },
        keyed: false,
        min_doc_count: 0,
        interval: f64::NAN,
        offset: 0.0,
        extended_bounds: None,
        hard_bounds: None,
    };
    with.aggregations = vec![ask(h.clone())];
    assert!(search_source(&with).is_err());
    h.interval = 1.0;
    h.extended_bounds = Some((Some(f64::INFINITY), None));
    with.aggregations = vec![ask(h)];
    assert!(search_source(&with).is_err());
}

#[test]
fn a_compound_order_reaches_both_histograms_as_its_first_criterion() {
    use oss_transport::actions::search_shard::{DateHistogramRequest, IntervalType};
    let by_count = OrderSpec {
        compound: true,
        items: vec![Order::CountAsc, Order::KeyAsc],
    };
    let mut date = leaf("d", AggKind::DateHistogram);
    date.histogram = Some(DateHistogramRequest {
        order: by_count.clone(),
        keyed: false,
        min_doc_count: 1,
        interval: "1d".to_owned(),
        interval_type: IntervalType::Calendar,
        offset: 0,
    });
    let mut with = read("request.match_all");
    with.aggregations = vec![
        date,
        ask(HistogramRequest {
            order: by_count,
            keyed: false,
            min_doc_count: 1,
            interval: 10.0,
            offset: 0.0,
            extended_bounds: None,
            hard_bounds: None,
        }),
    ];
    let s = search_source(&with).expect("a search source");
    let d = s.aggs[0].date_histogram.as_ref().expect("a date histogram");
    assert_eq!(d.order, HistogramOrder::CountAsc);
    let h = s.aggs[1].histogram.as_ref().expect("a histogram");
    assert_eq!(h.order, HistogramOrder::CountAsc);
    // A compound a request names, kept as is by the builder, is served too.
    let mut other = read("request.match_all");
    other.aggregations = vec![ask(HistogramRequest {
        order: OrderSpec {
            compound: true,
            items: vec![Order::CountAsc, Order::KeyDesc],
        },
        keyed: false,
        min_doc_count: 1,
        interval: 10.0,
        offset: 0.0,
        extended_bounds: None,
        hard_bounds: None,
    })];
    let s = search_source(&other).expect("a search source");
    let h = s.aggs[0].histogram.as_ref().expect("a histogram");
    assert_eq!(h.order, HistogramOrder::CountAsc);
}
