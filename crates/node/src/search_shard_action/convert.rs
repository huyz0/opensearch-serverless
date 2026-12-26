//! A forwarded search's decoded source as the search source the reader
//! runs: the query as the JSON a REST search would carry, read by the same
//! parser, so a query means here what it means on a REST search.

use oss_reader::dsl::{DslError, MAX_RECORDED_BYTES, Recorder, SearchSource, source};
use oss_transport::actions::search_shard::hit_options::{Sort, SortMode, SortOrder};
use oss_transport::actions::search_shard::{
    AggKind, AggRequest, DateHistogramRequest, HistogramRequest, IntervalType, Node, OrderSpec,
    Query, RangesRequest, Source, Value,
};
use serde_json::{Map, Number, Value as Json, json};

use super::convert_text::{match_body, text_body};

/// Why a decoded source could not become a search source.
#[derive(Debug)]
pub enum ConvertError {
    /// A number JSON cannot hold (not finite).
    Number(&'static str),
    /// The reader's parser refused what was built.
    Parse(DslError),
}

impl std::fmt::Display for ConvertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Number(what) => write!(f, "{what} is not a finite number"),
            Self::Parse(e) => write!(f, "{}", e.clone().into_failure().reason),
        }
    }
}

pub(super) fn number(value: f64, what: &'static str) -> Result<Json, ConvertError> {
    Number::from_f64(value)
        .map(Json::Number)
        .ok_or(ConvertError::Number(what))
}

pub(super) fn value(v: &Value) -> Result<Json, ConvertError> {
    Ok(match v {
        Value::Null => Json::Null,
        Value::Str(s) => Json::String(s.clone()), // ALLOC: one string, at most the request's bytes
        Value::Int(n) => json!(n),
        Value::Long(n) => json!(n),
        // A float widens the way Java's `Float.toString` text parses back.
        Value::Float(f) => number(
            f.to_string().parse::<f64>().unwrap_or(f64::NAN),
            "a float value",
        )?,
        Value::Double(d) => number(*d, "a double value")?,
        Value::Bool(b) => json!(b),
    })
}

fn boost(f: f32) -> Result<Json, ConvertError> {
    number(f.to_string().parse::<f64>().unwrap_or(f64::NAN), "a boost")
}

fn nodes(list: &[Node]) -> Result<Json, ConvertError> {
    list.iter()
        .map(node)
        .collect::<Result<Vec<_>, _>>()
        .map(Json::Array)
}

fn node(n: &Node) -> Result<Json, ConvertError> {
    let (kind, mut body) = match &n.query {
        Query::MatchAll => ("match_all", Map::new()),
        Query::Term {
            field,
            value: v,
            case_insensitive,
        } => {
            let mut inner = Map::new();
            inner.insert("value".to_owned(), value(v)?);
            if *case_insensitive {
                inner.insert("case_insensitive".to_owned(), json!(true));
            }
            let mut outer = Map::new();
            outer.insert(field.clone(), Json::Object(inner));
            ("term", outer)
        }
        Query::Terms { field, values } => {
            let mut outer = Map::new();
            outer.insert(
                field.clone(),
                Json::Array(values.iter().map(value).collect::<Result<_, _>>()?),
            );
            ("terms", outer)
        }
        Query::Range {
            field,
            from,
            to,
            include_lower,
            include_upper,
            time_zone,
            format,
            relation,
        } => {
            let mut inner = Map::new();
            if *from != Value::Null {
                inner.insert(
                    if *include_lower { "gte" } else { "gt" }.to_owned(),
                    value(from)?,
                );
            }
            if *to != Value::Null {
                inner.insert(
                    if *include_upper { "lte" } else { "lt" }.to_owned(),
                    value(to)?,
                );
            }
            for (key, text) in [
                ("time_zone", time_zone),
                ("format", format),
                ("relation", relation),
            ] {
                if let Some(text) = text {
                    inner.insert(key.to_owned(), json!(text));
                }
            }
            let mut outer = Map::new();
            outer.insert(field.clone(), Json::Object(inner));
            ("range", outer)
        }
        Query::Bool {
            must,
            must_not,
            should,
            filter,
            adjust_pure_negative,
            minimum_should_match,
        } => {
            let mut body = Map::new();
            for (key, list) in [
                ("must", must),
                ("must_not", must_not),
                ("should", should),
                ("filter", filter),
            ] {
                if !list.is_empty() {
                    body.insert(key.to_owned(), nodes(list)?);
                }
            }
            body.insert(
                "adjust_pure_negative".to_owned(),
                json!(adjust_pure_negative),
            );
            if let Some(m) = minimum_should_match {
                body.insert("minimum_should_match".to_owned(), json!(m));
            }
            ("bool", body)
        }
        Query::Ids(ids) => {
            let mut body = Map::new();
            body.insert("values".to_owned(), json!(ids));
            ("ids", body)
        }
        Query::Exists(field) => {
            let mut body = Map::new();
            body.insert("field".to_owned(), json!(field));
            ("exists", body)
        }
        Query::Match(m) => ("match", match_body(m)?),
        Query::Text(t) => (t.kind, text_body(t)?),
    };
    // `boost` and `_name` sit beside the field of a field query, in the
    // field's object, and in the body of any other.
    let carries_field = matches!(
        n.query,
        Query::Term { .. } | Query::Range { .. } | Query::Match(_)
    ) || matches!(&n.query, Query::Text(t) if t.field.is_some());
    let holder = if carries_field {
        body.values_mut().next().and_then(Json::as_object_mut)
    } else {
        Some(&mut body)
    };
    if let Some(holder) = holder {
        if (n.boost - 1.0).abs() > f32::EPSILON {
            holder.insert("boost".to_owned(), boost(n.boost)?);
        }
        if let Some(name) = &n.name {
            holder.insert("_name".to_owned(), json!(name));
        }
    }
    Ok(json!({ kind: Json::Object(body) }))
}

/// `source` as the JSON of a search body. Every shard's own size and sort are
/// the request's: `_source` is fetched with the document's version, sequence
/// number and primary term so the answer carries them.
fn body(source: &Source) -> Result<Json, ConvertError> {
    let mut top = Map::new();
    if let Some(q) = &source.query {
        top.insert("query".to_owned(), node(q)?);
    }
    if source.from >= 0 {
        top.insert("from".to_owned(), json!(source.from));
    }
    if source.size >= 0 {
        top.insert("size".to_owned(), json!(source.size));
    }
    if let Some(m) = source.min_score {
        top.insert("min_score".to_owned(), boost(m)?);
    }
    if source.terminate_after > 0 {
        top.insert("terminate_after".to_owned(), json!(source.terminate_after));
    }
    if let Some(up_to) = source.track_total_hits_up_to {
        // Java's sentinels: the largest int counts exactly, -1 not at all.
        top.insert(
            "track_total_hits".to_owned(),
            match up_to {
                i32::MAX => json!(true),
                -1 => json!(false),
                n => json!(n),
            },
        );
    }
    if let Some((fetch, includes, excludes)) = &source.fetch_source {
        top.insert(
            "_source".to_owned(),
            if !fetch {
                json!(false)
            } else if includes.is_empty() && excludes.is_empty() {
                json!(true)
            } else {
                json!({ "includes": includes, "excludes": excludes })
            },
        );
    }
    top.insert("version".to_owned(), json!(true));
    top.insert("seq_no_primary_term".to_owned(), json!(true));
    Ok(Json::Object(top))
}

/// An order as the body's `,"order":...` key.
fn order_json(order: &OrderSpec) -> Result<String, ConvertError> {
    let items: Vec<Json> = order
        .items
        .iter()
        .map(|o| {
            let (key, direction) = o.json();
            json!({ key: direction })
        })
        .collect();
    let value = if order.compound {
        Json::Array(items)
    } else {
        items.into_iter().next().unwrap_or(Json::Null)
    };
    let value = serde_json::to_string(&value).map_err(|_| ConvertError::Number("an order"))?;
    Ok(format!(",\"order\":{value}"))
}

/// A `range`'s or `date_range`'s options as the body's keys, each after a
/// comma: an unbounded end has no key, and a bound given as text is text.
fn range_options(r: &RangesRequest) -> Result<String, ConvertError> {
    let mut ranges = Vec::new();
    for a in &r.ranges {
        let mut one = Map::new();
        if let Some(key) = &a.key {
            one.insert("key".to_owned(), json!(key));
        }
        for (name, number, text) in [("from", a.from, &a.from_text), ("to", a.to, &a.to_text)] {
            if let Some(text) = text {
                one.insert(name.to_owned(), json!(text));
            } else if number.is_finite() {
                let n = Number::from_f64(number).ok_or(ConvertError::Number("a range bound"))?;
                one.insert(name.to_owned(), Json::Number(n));
            }
        }
        ranges.push(Json::Object(one));
    }
    let ranges = serde_json::to_string(&ranges).map_err(|_| ConvertError::Number("the ranges"))?;
    Ok(format!(",\"keyed\":{},\"ranges\":{ranges}", r.keyed))
}

/// A histogram's order as the reader takes it: one criterion. The wire
/// reads only `_key` and `_count` criteria, and a shard answers its buckets
/// by key ascending whatever the order (`AbstractHistogramAggregator`), the
/// coordinator reducing with the order it sent and the answer echoes; so a
/// compound (which `HistogramAggregationBuilder.order` makes of any order
/// but a key order, broken by `_key` ascending) is sent as its first.
fn histogram_order(order: &OrderSpec) -> OrderSpec {
    match order.items.first() {
        Some(first) if order.compound => OrderSpec {
            compound: false,
            // ALLOC: one order.
            items: vec![*first],
        },
        // ALLOC: at most the request's orders.
        _ => order.clone(),
    }
}

/// A `date_histogram`'s options as the body's keys, each after a comma.
fn histogram_options(h: &DateHistogramRequest) -> Result<String, ConvertError> {
    let key = match h.interval_type {
        IntervalType::Fixed => "fixed_interval",
        IntervalType::Calendar => "calendar_interval",
    };
    let interval =
        serde_json::to_string(&h.interval).map_err(|_| ConvertError::Number("an interval"))?;
    let mut text = format!(
        ",\"{key}\":{interval},\"offset\":{},\"keyed\":{},\"min_doc_count\":{}",
        h.offset, h.keyed, h.min_doc_count
    );
    text.push_str(&order_json(&histogram_order(&h.order))?);
    Ok(text)
}

/// A numeric `histogram`'s options as the body's keys, each after a comma;
/// a bound object names only the ends given.
fn numeric_histogram_options(h: &HistogramRequest) -> Result<String, ConvertError> {
    // ALLOC: at most six keys and two bound objects of two ends, once a
    // histogram of the request.
    let mut body = Map::new();
    body.insert("interval".to_owned(), number(h.interval, "an interval")?);
    body.insert("offset".to_owned(), number(h.offset, "an offset")?);
    body.insert("keyed".to_owned(), json!(h.keyed));
    body.insert("min_doc_count".to_owned(), json!(h.min_doc_count));
    for (key, bounds) in [
        ("extended_bounds", h.extended_bounds),
        ("hard_bounds", h.hard_bounds),
    ] {
        let Some((min, max)) = bounds else { continue };
        let mut ends = Map::new();
        for (end, v) in [("min", min), ("max", max)] {
            if let Some(v) = v {
                ends.insert(end.to_owned(), number(v, "a histogram bound")?);
            }
        }
        body.insert(key.to_owned(), Json::Object(ends));
    }
    let body = serde_json::to_string(&body).map_err(|_| ConvertError::Number("a histogram"))?;
    // `{...}` without its braces, after a comma.
    let inner = body
        .get(1..body.len().saturating_sub(1))
        .unwrap_or_default();
    let mut text = format!(",{inner}");
    text.push_str(&order_json(&histogram_order(&h.order))?);
    Ok(text)
}

/// A `terms`' options as the body's keys, each after a comma.
fn terms_options(
    t: &oss_transport::actions::search_shard::TermsRequest,
) -> Result<String, ConvertError> {
    let mut text = format!(
        ",\"size\":{},\"min_doc_count\":{},\"shard_min_doc_count\":{},\"show_term_doc_count_error\":{}",
        t.size, t.min_doc_count, t.shard_min_doc_count, t.show_error
    );
    if t.shard_size >= 0 {
        text.push_str(&format!(",\"shard_size\":{}", t.shard_size));
    }
    if !t.order.is_default() {
        text.push_str(&order_json(&t.order)?);
    }
    Ok(text)
}

/// A `multi_terms`' options as the body's keys, each after a comma; the
/// error bound is written only when asked for, which the reader refuses.
fn multi_options(
    t: &oss_transport::actions::search_shard::TermsRequest,
) -> Result<String, ConvertError> {
    let mut text = format!(
        ",\"size\":{},\"min_doc_count\":{},\"shard_min_doc_count\":{}",
        t.size, t.min_doc_count, t.shard_min_doc_count
    );
    if t.show_error {
        text.push_str(",\"show_term_doc_count_error\":true");
    }
    if t.shard_size >= 0 {
        text.push_str(&format!(",\"shard_size\":{}", t.shard_size));
    }
    if !t.order.is_default() {
        text.push_str(&order_json(&t.order)?);
    }
    Ok(text)
}

/// The aggregations as a body's `aggs` object, in request order, with each
/// bucket aggregation's own sub-aggregations after its options.
fn write_aggs(aggs: &[AggRequest], text: &mut Vec<u8>) -> Result<(), ConvertError> {
    text.push(b'{');
    for (i, a) in aggs.iter().enumerate() {
        if i > 0 {
            text.push(b',');
        }
        let name = serde_json::to_vec(&a.name).map_err(|_| ConvertError::Number("a name"))?;
        let field = serde_json::to_vec(&a.field).map_err(|_| ConvertError::Number("a field"))?;
        text.extend_from_slice(&name);
        if let Some(m) = &a.multi {
            text.extend_from_slice(format!(":{{\"{}\":{{\"terms\":[", a.kind.name()).as_bytes());
            for (at, f) in m.fields.iter().enumerate() {
                if at > 0 {
                    text.push(b',');
                }
                let f = serde_json::to_vec(f).map_err(|_| ConvertError::Number("a field"))?;
                text.extend_from_slice(b"{\"field\":");
                text.extend_from_slice(&f);
                text.push(b'}');
            }
            text.push(b']');
            text.extend_from_slice(multi_options(&m.options)?.as_bytes());
            text.extend_from_slice(b"}}");
            continue;
        }
        text.extend_from_slice(format!(":{{\"{}\":{{\"field\":", a.kind.name()).as_bytes());
        text.extend_from_slice(&field);
        if let Some(t) = a.precision_threshold {
            text.extend_from_slice(format!(",\"precision_threshold\":{t}").as_bytes());
        }
        if let Some(t) = &a.terms {
            text.extend_from_slice(terms_options(t)?.as_bytes());
        }
        if let Some(h) = &a.histogram {
            text.extend_from_slice(histogram_options(h)?.as_bytes());
        }
        if let Some(h) = &a.numeric_histogram {
            text.extend_from_slice(numeric_histogram_options(h)?.as_bytes());
        }
        if let Some(g) = &a.geo {
            let point = |n: f64| {
                serde_json::Number::from_f64(n).ok_or(ConvertError::Number("a geo origin"))
            };
            let origin = json!({"lat": point(g.lat)?, "lon": point(g.lon)?});
            text.extend_from_slice(
                format!(
                    ",\"origin\":{origin},\"unit\":\"{}\",\"distance_type\":\"{}\"",
                    g.unit_name(),
                    g.distance_type()
                )
                .as_bytes(),
            );
        }
        if let Some(r) = &a.ranges {
            text.extend_from_slice(range_options(r)?.as_bytes());
        }
        if let Some(r) = &a.rare {
            text.extend_from_slice(format!(",\"max_doc_count\":{}", r.max_doc_count).as_bytes());
        }
        if a.kind == AggKind::GeoBounds {
            text.extend_from_slice(format!(",\"wrap_longitude\":{}", a.wrap_longitude).as_bytes());
        }
        if let Some(p) = &a.percentiles {
            let keys = serde_json::to_string(&p.keys)
                .map_err(|_| ConvertError::Number("a percentile key"))?;
            let key = if a.kind == AggKind::PercentileRanks {
                "values"
            } else {
                "percents"
            };
            text.extend_from_slice(format!(",\"{key}\":{keys},\"keyed\":{}", p.keyed).as_bytes());
            if let Some(c) = p.compression {
                let c =
                    serde_json::to_string(&c).map_err(|_| ConvertError::Number("a compression"))?;
                text.extend_from_slice(format!(",\"tdigest\":{{\"compression\":{c}}}").as_bytes());
            }
        }
        text.push(b'}');
        if !a.subs.is_empty() {
            text.extend_from_slice(b",\"aggs\":");
            write_aggs(&a.subs, text)?;
        }
        text.push(b'}');
    }
    text.push(b'}');
    Ok(())
}

/// The search source `source` stands for.
///
/// # Errors
///
/// [`ConvertError`] for a number JSON cannot hold, or a source the reader's
/// parser refuses.
pub fn search_source(source: &Source) -> Result<SearchSource, ConvertError> {
    search_source_sorted(source, &[])
}

/// One sort key as the body's `sort` writes it.
fn sort_key(key: &Sort) -> Result<Json, ConvertError> {
    let order = |o: SortOrder| match o {
        SortOrder::Asc => "asc",
        SortOrder::Desc => "desc",
    };
    Ok(match key {
        Sort::Score(o) => json!({ "_score": { "order": order(*o) } }),
        Sort::Field(f) => {
            let mut options = Map::new();
            if let Some(o) = f.order {
                options.insert("order".to_owned(), json!(order(o)));
            }
            if !matches!(f.missing, Value::Null) {
                options.insert("missing".to_owned(), value(&f.missing)?);
            }
            if let Some(mode) = f.mode {
                let name = match mode {
                    SortMode::Min => "min",
                    SortMode::Max => "max",
                    SortMode::Sum => "sum",
                    SortMode::Avg => "avg",
                    SortMode::Median => "median",
                };
                options.insert("mode".to_owned(), json!(name));
            }
            if let Some(t) = &f.unmapped_type {
                options.insert("unmapped_type".to_owned(), json!(t));
            }
            if let Some(t) = &f.numeric_type {
                options.insert("numeric_type".to_owned(), json!(t));
            }
            let mut one = Map::new();
            // ALLOC: one name a sort key.
            one.insert(f.field.clone(), Json::Object(options));
            Json::Object(one)
        }
    })
}

/// As [`search_source`], sorted by `sort` in order; by score when empty.
///
/// # Errors
///
/// As [`search_source`].
pub fn search_source_sorted(source: &Source, sort: &[Sort]) -> Result<SearchSource, ConvertError> {
    let mut top = body(source)?;
    if !sort.is_empty()
        && let Json::Object(map) = &mut top
    {
        let keys = sort.iter().map(sort_key).collect::<Result<Vec<_>, _>>()?;
        map.insert("sort".to_owned(), Json::Array(keys));
    }
    let mut text = serde_json::to_vec(&top).map_err(|_| ConvertError::Number("the body"))?;
    if !source.aggregations.is_empty() {
        // Written by hand after the rest of the body: a JSON map would sort
        // the aggregations, and the answer lists them in the request's order.
        text.pop(); // the closing brace
        text.extend_from_slice(b",\"aggs\":");
        write_aggs(&source.aggregations, &mut text)?;
        text.push(b'}');
    }
    let mut rec = Recorder::new(MAX_RECORDED_BYTES);
    let mut tokenizer = source::tokenizer();
    tokenizer
        .feed(&text, &mut rec)
        .map_err(ConvertError::Parse)?;
    tokenizer.finish(&mut rec).map_err(ConvertError::Parse)?;
    SearchSource::parse(&rec).map_err(ConvertError::Parse)
}
