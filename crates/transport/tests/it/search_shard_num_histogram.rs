//! The numeric `histogram` aggregation of a shard search against the bytes
//! OpenSearch 3.10.0 writes (`fixtures/search-shard/java-histogram-3.10.0.txt`).

use oss_transport::actions::search_shard::*;
use oss_transport::stream::{Input, Output};

const RECORDED: &str = include_str!("../../../../fixtures/search-shard/java-histogram-3.10.0.txt");

fn recorded(name: &str) -> Vec<u8> {
    let hex = RECORDED
        .lines()
        .find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix(' ')))
        .unwrap_or_else(|| panic!("no fixture {name}"));
    hex.as_bytes()
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).expect("ascii"), 16).expect("hex"))
        .collect()
}

fn agg(name: &str, kind: AggKind, field: &str) -> AggRequest {
    AggRequest {
        name: name.to_owned(),
        kind,
        field: field.to_owned(),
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

fn one(order: Order) -> OrderSpec {
    OrderSpec {
        compound: false,
        items: vec![order],
    }
}

fn spec(interval: f64) -> HistogramRequest {
    HistogramRequest {
        order: one(Order::KeyAsc),
        keyed: false,
        min_doc_count: 0,
        interval,
        offset: 0.0,
        extended_bounds: None,
        hard_bounds: None,
    }
}

fn histogram(name: &str, h: HistogramRequest) -> AggRequest {
    let mut a = agg(name, AggKind::Histogram, "n");
    a.numeric_histogram = Some(h);
    a
}

fn round_trips(wire: &[u8], expected: &[AggRequest]) {
    let mut input = Input::new(wire);
    assert_eq!(aggs::read(&mut input).expect("reads"), expected);
    input.finish("aggregations").expect("all read");
    let mut buf = Vec::new();
    aggs::write(expected, &mut Output::new(&mut buf, 1 << 20)).expect("writes");
    assert_eq!(buf, wire);
}

#[test]
fn the_histogram_builders_are_the_bytes_java_wrote() {
    // The builder breaks a count order's ties by key ascending.
    let other = HistogramRequest {
        order: OrderSpec {
            compound: true,
            items: vec![Order::CountDesc, Order::KeyAsc],
        },
        keyed: true,
        min_doc_count: 2,
        interval: 2.5,
        offset: 1.25,
        extended_bounds: None,
        hard_bounds: None,
    };
    round_trips(
        &recorded("request.histogram"),
        &[histogram("h", spec(10.0)), histogram("o", other)],
    );
    let mut b = spec(5.0);
    b.extended_bounds = Some((Some(-10.0), Some(50.0)));
    b.hard_bounds = Some((Some(0.0), None));
    let mut c = spec(5.0);
    c.extended_bounds = Some((None, Some(40.0)));
    round_trips(
        &recorded("request.histogram_bounds"),
        &[histogram("b", b), histogram("c", c)],
    );
    let mut with_sub = histogram("h", spec(10.0));
    with_sub.subs = vec![agg("m", AggKind::Max, "v")];
    round_trips(&recorded("request.histogram_subs"), &[with_sub]);
    let mut compound = spec(10.0);
    compound.order = OrderSpec {
        compound: true,
        items: vec![Order::CountAsc, Order::KeyDesc],
    };
    round_trips(
        &recorded("request.histogram_compound"),
        &[histogram("h", compound)],
    );
}

fn max(v: f64) -> Vec<SubAnswer> {
    vec![SubAnswer {
        name: "m".to_owned(),
        value: AggValue::Max(v),
        date: false,
    }]
}

fn written(name: &str, a: HistogramAnswer, date: bool) -> Vec<u8> {
    let mut buf = Vec::new();
    aggs::write_answers(
        &[AggAnswer {
            name,
            value: AggValue::Histogram(a),
            date,
        }],
        &mut Output::new(&mut buf, 1 << 20),
    )
    .expect("writes");
    buf
}

fn empty(interval: f64, min: f64, max: f64) -> Option<HistogramEmpty> {
    Some(HistogramEmpty {
        interval,
        offset: 0.0,
        min_bound: min,
        max_bound: max,
        subs: Vec::new(),
    })
}

fn answer(keys: Vec<f64>, counts: Vec<i64>) -> HistogramAnswer {
    HistogramAnswer {
        order: one(Order::KeyAsc),
        min_doc_count: 0,
        empty: empty(10.0, f64::INFINITY, f64::NEG_INFINITY),
        keyed: false,
        keys,
        counts,
        subs: Vec::new(),
    }
}

#[test]
fn a_histogram_answer_is_the_bytes_java_wrote() {
    let two = || answer(vec![0.0, 20.0], vec![3, 1]);
    assert_eq!(written("h", two(), false), recorded("response.histogram"));
    let mut with_subs = two();
    if let Some(e) = with_subs.empty.as_mut() {
        e.subs = max(f64::NEG_INFINITY);
    }
    with_subs.subs = vec![max(4.0), max(4.0)];
    assert_eq!(
        written("h", with_subs, false),
        recorded("response.histogram_subs")
    );
    let mut bounds = answer(Vec::new(), Vec::new());
    bounds.empty = empty(5.0, -10.0, 50.0);
    assert_eq!(
        written("b", bounds, false),
        recorded("response.histogram_bounds")
    );
}

#[test]
fn a_minimum_above_zero_writes_no_empty_bucket_info() {
    let mut a = answer(vec![3.75], vec![2]);
    a.order = one(Order::CountDesc);
    a.min_doc_count = 2;
    a.empty = None;
    a.keyed = true;
    assert_eq!(written("o", a, false), recorded("response.histogram_min2"));
}

#[test]
fn a_date_field_s_histogram_carries_the_date_format() {
    let mut a = answer(vec![86_400_000.0], vec![1]);
    a.min_doc_count = 1;
    a.empty = None;
    assert_eq!(written("d", a, true), recorded("response.histogram_date"));
}

#[test]
fn a_minimum_of_zero_without_empty_bucket_info_is_not_written() {
    let mut a = answer(Vec::new(), Vec::new());
    a.empty = None;
    let mut buf = Vec::new();
    let got = aggs::write_answers(
        &[AggAnswer {
            name: "h",
            value: AggValue::Histogram(a),
            date: false,
        }],
        &mut Output::new(&mut buf, 1 << 20),
    );
    assert!(got.is_err());
}

#[test]
fn an_order_by_a_sub_aggregation_is_refused_by_name() {
    let mut wire = recorded("request.histogram_subs");
    // The order is the byte after the time zone's `false`: key ascending (4)
    // becomes an aggregation order (0).
    let at = wire
        .windows(3)
        .rposition(|w| w == [0xFF, 0x00, 0x04])
        .expect("order")
        + 2;
    wire[at] = 0;
    assert!(matches!(
        aggs::read(&mut Input::new(&wire)),
        Err(Refusal::Unsupported("an order by a sub-aggregation"))
    ));
}

#[test]
fn a_truncated_builder_is_malformed() {
    let wire = recorded("request.histogram_bounds");
    for cut in 1..wire.len() {
        assert!(aggs::read(&mut Input::new(&wire[..cut])).is_err(), "{cut}");
    }
}

#[test]
fn counts_or_sub_aggregation_lists_not_one_a_key_are_not_written() {
    let mut short = answer(vec![0.0, 20.0], vec![3]);
    short.min_doc_count = 1;
    let mut subs = answer(vec![0.0, 20.0], vec![3, 1]);
    subs.subs = vec![max(4.0)];
    for a in [short, subs] {
        let mut buf = Vec::new();
        let got = aggs::write_answers(
            &[AggAnswer {
                name: "h",
                value: AggValue::Histogram(a),
                date: false,
            }],
            &mut Output::new(&mut buf, 1 << 20),
        );
        assert!(got.is_err());
    }
}
