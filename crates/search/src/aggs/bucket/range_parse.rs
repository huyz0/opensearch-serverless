//! `range`'s body: `RangeAggregationBuilder`'s `ObjectParser`
//! (`ValuesSourceAggregationBuilder.declareFields` and its own `keyed` and
//! `ranges`) and `RangeAggregator.Range.PARSER`, at OpenSearch 3.10.0, and
//! `AbstractRangeBuilder.sortRanges`.

use crate::aggs::bucket::range::{RangeDef, RangeSpec, sort_ranges};
use crate::aggs::metric::percentiles::double_value;
use crate::date_pattern::DatePattern;
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{bool_value, suggest};

/// Every key `range` declares.
const KEYS: &[&str] = &[
    "field",
    "missing",
    "value_type",
    "format",
    "script",
    "keyed",
    "ranges",
];

/// Every key `date_range` declares.
const DATE_KEYS: &[&str] = &[
    "field",
    "missing",
    "value_type",
    "format",
    "script",
    "time_zone",
    "keyed",
    "ranges",
];

/// A bound given as text: the milliseconds it parsed to, the text, and the
/// range and end it bounds.
struct TextBound {
    millis: f64,
    text: String,
    range: usize,
    from: bool,
}

/// A `time_zone`, the parser on it: a zone id, or hours east of UTC as a
/// number (`ZoneOffset.ofHours`).
fn time_zone(p: &Parser<'_>, kind: Kind) -> Result<crate::date_zone::TimeZone, DslError> {
    let text = p.text();
    let zone = if kind == Kind::Number {
        text.parse::<i64>()
            .ok()
            .filter(|h| h.abs() <= 18)
            .map(|h| crate::date_zone::TimeZone {
                fixed: h.saturating_mul(3600),
                region: None,
            })
    } else {
        crate::date_zone::parse_time_zone(text)
    };
    zone.ok_or_else(|| {
        // ALLOC: error path; one message.
        DslError::unsupported(&format!(
            "the [date_range] aggregation's time zone [{text}]"
        ))
    })
}

/// Every key a range declares.
const RANGE_KEYS: &[&str] = &["key", "from", "to"];

/// The field and options of a `range` body, the parser on its start.
pub fn parse_range_body(p: &mut Parser<'_>, name: &str) -> Result<(String, RangeSpec), DslError> {
    parse_body(p, name, "range")
}

/// The field and options of a `date_range` body, the parser on its start:
/// the `range`'s, each bound a number of epoch milliseconds or a date.
pub fn parse_date_range_body(
    p: &mut Parser<'_>,
    name: &str,
) -> Result<(String, RangeSpec), DslError> {
    parse_body(p, name, "date_range")
}

fn parse_body(p: &mut Parser<'_>, name: &str, agg: &str) -> Result<(String, RangeSpec), DslError> {
    let keys = if agg == "range" { KEYS } else { DATE_KEYS };
    let mut field: Option<String> = None;
    let mut spec = RangeSpec {
        date: agg == "date_range",
        ..RangeSpec::default()
    };
    // The bounds given as text, each with the milliseconds it parsed to.
    // ALLOC: one entry a text bound, bounded by the body's recording.
    let mut texts: Vec<TextBound> = Vec::new();
    let mut key = "";
    let mut key_at = p.location();
    loop {
        let kind = match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {
                key = p.text();
                key_at = p.location();
                continue;
            }
            Some(kind) => kind,
        };
        if !keys.contains(&key) {
            return Err(DslError::xcontent(
                key_at,
                // ALLOC: error path; one message.
                &format!("[{agg}] unknown field [{key}]{}", suggest(key, keys)),
                None,
            ));
        }
        if !(matches!(key, "field" | "keyed" | "ranges")
            || matches!(key, "format" | "time_zone") && agg == "date_range")
        {
            // ALLOC: error path; one message.
            return Err(DslError::unsupported(&format!(
                "the [{agg}] aggregation's [{key}]"
            )));
        }
        let accepted = match key {
            "field" | "format" => kind == Kind::String,
            "keyed" => matches!(kind, Kind::Bool | Kind::String),
            // `ObjectParser.ValueType.LONG`: a zone id, or hours as a number.
            "time_zone" => matches!(kind, Kind::String | Kind::Number),
            _ => matches!(kind, Kind::StartArray | Kind::StartObject),
        };
        if !accepted {
            return Err(DslError::xcontent(
                p.location(),
                // ALLOC: error path; one message.
                &format!(
                    "[{agg}] {key} doesn't support values of type: {}",
                    kind.name()
                ),
                None,
            ));
        }
        match key {
            // ALLOC: one field name an aggregation, bounded by the body's recording.
            "field" => field = Some(p.text().to_owned()),
            "keyed" => {
                spec.keyed = bool_value(p).map_err(|cause| {
                    DslError::xcontent(
                        p.location(),
                        // ALLOC: error path; one message.
                        &format!("[{agg}] failed to parse field [keyed]"),
                        Some(cause),
                    )
                })?;
            }
            "format" => {
                let text = p.text();
                spec.format = Some(DatePattern::parse(text).ok_or_else(|| {
                    // ALLOC: error path; one message.
                    DslError::unsupported(&format!(
                        "the [date_range] aggregation's [format] of [{text}]"
                    ))
                })?);
            }
            "time_zone" => spec.zone = Some(time_zone(p, kind)?),
            _ => parse_ranges(p, kind, &mut spec.ranges, &mut texts, agg)?,
        }
    }
    // A text bound is read in the zone, which may follow the ranges.
    if spec.zone.is_some() {
        for bound in &mut texts {
            let millis = crate::date::parse_to_millis_with(
                &bound.text,
                false,
                crate::aggs::bucket::range::zoned(spec.zone),
            )
            .map_err(|e| DslError::Failure(e.into_failure(&bound.text)))?;
            // ARITH: none; a date's milliseconds are far below 2^53.
            #[allow(clippy::cast_precision_loss)]
            let millis = millis as f64;
            bound.millis = millis;
            if let Some(range) = spec.ranges.get_mut(bound.range) {
                if bound.from {
                    range.from = millis;
                } else {
                    range.to = millis;
                }
            }
        }
    }
    check_texts(spec.format.as_ref(), spec.zone, &texts)?;
    let field = field.ok_or_else(|| {
        DslError::illegal("Required one of fields [field, script], but none were specified. ")
    })?;
    if spec.ranges.is_empty() {
        return Err(DslError::illegal(
            // ALLOC: error path; one message.
            format!("No [ranges] specified for the [{name}] aggregation"),
        ));
    }
    // Ranges with date math sort once it is read at the request's instant.
    if !spec.pending() {
        sort_ranges(&mut spec.ranges);
    }
    Ok((field, spec))
}

/// The ranges of a `ranges` value of the aggregation `agg`, which takes no text bound.
pub(crate) fn parse_ranges_of(
    p: &mut Parser<'_>,
    kind: Kind,
    out: &mut Vec<RangeDef>,
    agg: &str,
) -> Result<(), DslError> {
    // ALLOC: empty; no text bound is read here.
    let mut texts = Vec::new();
    parse_ranges(p, kind, out, &mut texts, agg)
}

/// The ranges of a `ranges` value: an array of range objects, or one object.
fn parse_ranges(
    p: &mut Parser<'_>,
    kind: Kind,
    out: &mut Vec<RangeDef>,
    texts: &mut Vec<TextBound>,
    agg: &str,
) -> Result<(), DslError> {
    let failed = |p: &Parser<'_>, cause: DslError| {
        DslError::xcontent(
            p.location(),
            // ALLOC: error path; one message.
            &format!("[{agg}] failed to parse field [ranges]"),
            Some(cause),
        )
    };
    if kind == Kind::StartObject {
        let def = parse_range(p, texts, out.len(), agg).map_err(|e| failed(p, e))?;
        out.push(def);
        return Ok(());
    }
    loop {
        match p.next_token() {
            Some(Kind::EndArray) | None => return Ok(()),
            Some(Kind::StartObject) => {
                let def = parse_range(p, texts, out.len(), agg).map_err(|e| failed(p, e))?;
                // ALLOC: one range, bounded by the body's recording.
                out.push(def);
            }
            Some(other) => {
                return Err(failed(
                    p,
                    DslError::xcontent(
                        p.location(),
                        // ALLOC: error path; one message.
                        &format!(
                            "[{agg}] ranges doesn't support values of type: {}",
                            other.name()
                        ),
                        None,
                    ),
                ));
            }
        }
    }
}

/// One range object, the parser on its start: `key`, `from` and `to`, each
/// optional, `from` and `to` a number or null. A bound given as text is
/// parsed by the field's format, which is not served yet.
fn parse_range(
    p: &mut Parser<'_>,
    texts: &mut Vec<TextBound>,
    range: usize,
    agg: &str,
) -> Result<RangeDef, DslError> {
    let mut def = RangeDef {
        key: None,
        from: f64::NEG_INFINITY,
        to: f64::INFINITY,
        math: None,
    };
    let mut key = "";
    let mut key_at = p.location();
    loop {
        let kind = match p.next_token() {
            Some(Kind::EndObject) | None => return Ok(def),
            Some(Kind::FieldName) => {
                key = p.text();
                key_at = p.location();
                continue;
            }
            Some(kind) => kind,
        };
        if !RANGE_KEYS.contains(&key) {
            return Err(DslError::xcontent(
                key_at,
                // ALLOC: error path; one message.
                &format!("[{agg}] unknown field [{key}]{}", suggest(key, RANGE_KEYS)),
                None,
            ));
        }
        match (key, kind) {
            // `ValueType.DOUBLE` reads a string or a number as text.
            // ALLOC: one key a range, bounded by the body's recording.
            ("key", Kind::String | Kind::Number) => def.key = Some(p.text().to_owned()),
            ("from" | "to", Kind::Null) => {}
            ("from" | "to", Kind::Number) => {
                let value = double_value(kind, p.text()).map_err(|cause| {
                    DslError::xcontent(
                        p.location(),
                        // ALLOC: error path; one message.
                        &format!("[{agg}] failed to parse field [{key}]"),
                        Some(cause),
                    )
                })?;
                if key == "from" {
                    def.from = value;
                } else {
                    def.to = value;
                }
            }
            ("from" | "to", Kind::String) if agg == "date_range" => {
                match date_bound(p, key, agg)? {
                    Some(value) => {
                        // ALLOC: one text a text bound, bounded by the body's recording.
                        texts.push(TextBound {
                            millis: value,
                            text: p.text().to_owned(),
                            range,
                            from: key == "from",
                        });
                        if key == "from" {
                            def.from = value;
                        } else {
                            def.to = value;
                        }
                    }
                    None => {
                        // ALLOC: one pair a range with date math, and its text.
                        let math = def.math.get_or_insert_with(Box::default);
                        let text = Some(p.text().to_owned());
                        if key == "from" {
                            math.0 = text;
                        } else {
                            math.1 = text;
                        }
                    }
                }
            }
            ("from" | "to", Kind::String) => {
                // ALLOC: error path; one message.
                return Err(DslError::unsupported(&format!(
                    "a [{agg}]'s [{key}] given as text"
                )));
            }
            _ => {
                return Err(DslError::xcontent(
                    p.location(),
                    // ALLOC: error path; one message.
                    &format!(
                        "[{agg}] {key} doesn't support values of type: {}",
                        kind.name()
                    ),
                    None,
                ));
            }
        }
    }
}

/// A `date_range` bound given as text, the parser on it: a date in the
/// default format as epoch milliseconds, or nothing for date math (`now`,
/// `||`), which is checked here and read at the request's instant later.
fn date_bound(p: &Parser<'_>, key: &str, agg: &str) -> Result<Option<f64>, DslError> {
    let text = p.text();
    let parsed = match crate::date::parse_to_millis(text, false) {
        Err(crate::date::DateError::Math) => {
            crate::date_math::parse_at(text, false, Some(0)).map(|_| None)
        }
        // ARITH: none; a date's milliseconds are far below 2^53.
        #[allow(clippy::cast_precision_loss)]
        other => other.map(|millis| Some(millis as f64)),
    };
    match parsed {
        Ok(bound) => Ok(bound),
        Err(e) => Err(DslError::xcontent(
            p.location(),
            // ALLOC: error path; one message.
            &format!("[{agg}] failed to parse field [{key}]"),
            Some(DslError::Failure(e.into_failure(text))),
        )),
    }
}

/// A bound given as text is parsed by the aggregation's `format`, which this
/// node only prints: it is served when the format prints the parsed instant
/// as the very text given (the default parser then reads what the format
/// would), and refused otherwise.
fn check_texts(
    format: Option<&DatePattern>,
    zone: Option<crate::date_zone::TimeZone>,
    texts: &[TextBound],
) -> Result<(), DslError> {
    let Some(pattern) = format else {
        return Ok(());
    };
    for TextBound { millis, text, .. } in texts {
        // ALLOC: one date text, bounded by the format.
        let mut printed = Vec::new();
        // ARITH: none; a parsed date's milliseconds are far below 2^63.
        #[allow(clippy::cast_possible_truncation)]
        let millis = *millis as i64;
        let wrote = pattern.write(
            &mut printed,
            millis,
            crate::aggs::bucket::range::offset_ms(zone, millis),
        );
        if wrote.is_err() || printed != text.as_bytes() {
            return Err(DslError::unsupported(
                // ALLOC: error path; one message.
                &format!("a date_range bound [{text}] that is not in the [format]'s own text"),
            ));
        }
    }
    Ok(())
}
