//! `ip_range`'s body: `IpRangeAggregationBuilder`'s `ObjectParser`
//! (`ValuesSourceAggregationBuilder.declareFields`, `keyed` and `ranges`),
//! `parseRange` and `Range`'s constructors, `BinaryRangeAggregator`'s sort
//! of the ranges and `InternalBinaryRange.Bucket.generateKey`, at
//! OpenSearch 3.10.0. Each range is counted as the filter
//! `range { field: { gte: from, lt: to } }`, which matches a document once
//! if any of its addresses falls inside, as `BinaryRangeAggregator` counts it.

use std::cmp::Ordering;

use oss_doc::ip::{self, Encoded};

use crate::aggs::bucket::filters::FiltersSpec;
use crate::date::DateSpec;
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{bool_value, suggest};
use crate::dsl::{Query, Value};

/// Every key `ip_range` declares.
const KEYS: &[&str] = &["field", "missing", "value_type", "keyed", "ranges"];

/// `InetAddressPoint.MAX_VALUE`, encoded.
const MAX: Encoded = [0xff; 16];

/// One range: its key, if given, and its bounds, `from` included and `to` excluded.
struct IpRange {
    key: Option<String>,
    from: Option<Encoded>,
    to: Option<Encoded>,
}

fn failure_of(f: crate::failure::Failure) -> DslError {
    DslError::Failure(f)
}

/// `InetAddresses.forString`, failing as `Range`'s constructor does.
fn address(text: &str) -> Result<Encoded, DslError> {
    crate::ip_query::parse(text).map_err(failure_of)
}

/// `Range(key, mask)`: the block's first address, or none from `::`, and the
/// address after its last, or none past the last address.
fn mask(key: Option<String>, text: &str) -> Result<IpRange, DslError> {
    let (lower, upper) = crate::ip_query::cidr(text).map_err(failure_of)?;
    Ok(IpRange {
        // `parseRange` keys a block by its text when no key is given.
        // ALLOC: one key a range, bounded by the body's recording.
        key: Some(key.unwrap_or_else(|| text.to_owned())),
        from: (lower != [0; 16]).then_some(lower),
        to: (upper != MAX).then(|| crate::ip_query::step(upper, true)),
    })
}

/// `parseRange`: one range object, the parser on its start.
fn parse_range(p: &mut Parser<'_>) -> Result<IpRange, DslError> {
    let (mut key, mut from, mut to, mut block) = (None, None, None, None);
    let mut name = "";
    loop {
        let kind = match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {
                name = p.text();
                continue;
            }
            Some(kind) => kind,
        };
        let scalar = matches!(kind, Kind::String | Kind::Number | Kind::Bool);
        // ALLOC: one bound or key, bounded by the body's recording.
        let text = || p.text().to_owned();
        match name {
            "key" if scalar => key = Some(text()),
            "from" if scalar => from = Some(text()),
            "to" if scalar => to = Some(text()),
            "from" | "to" if kind == Kind::Null => {}
            "mask" if scalar => block = Some(text()),
            _ => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!("Unexpected ip range parameter: [{name}]"),
                ));
            }
        }
    }
    if let Some(block) = block {
        return mask(key, &block);
    }
    Ok(IpRange {
        key,
        from: from.as_deref().map(address).transpose()?,
        to: to.as_deref().map(address).transpose()?,
    })
}

/// The ranges of a `ranges` value: an array of range objects, or one object.
fn parse_ranges(p: &mut Parser<'_>, kind: Kind, out: &mut Vec<IpRange>) -> Result<(), DslError> {
    let failed = |p: &Parser<'_>, cause: DslError| {
        DslError::xcontent(
            p.location(),
            "[ip_range] failed to parse field [ranges]",
            Some(cause),
        )
    };
    if kind == Kind::StartObject {
        let range = parse_range(p).map_err(|e| failed(p, e))?;
        out.push(range);
        return Ok(());
    }
    loop {
        match p.next_token() {
            Some(Kind::EndArray) | None => return Ok(()),
            Some(Kind::StartObject) => {
                let range = parse_range(p).map_err(|e| failed(p, e))?;
                // ALLOC: one range, bounded by the body's recording.
                out.push(range);
            }
            Some(other) => {
                let cause = DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!("[ranges] must contain objects, but hit a {}", other.name()),
                );
                return Err(failed(p, cause));
            }
        }
    }
}

/// `BinaryRangeAggregator.RANGE_COMPARATOR`: by `from`, none first, then by
/// `to`, none last.
fn compare(a: &IpRange, b: &IpRange) -> Ordering {
    let from = match (&a.from, &b.from) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(x), Some(y)) => x.cmp(y),
    };
    from.then_with(|| match (&a.to, &b.to) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => x.cmp(y),
    })
}

/// The field and the filters of an `ip_range` body, the parser on its
/// start: one filter a range, in `BinaryRangeAggregator`'s order, each keyed
/// as given or by `generateKey`, with its bounds' text.
pub fn parse_ip_range_body(
    p: &mut Parser<'_>,
    name: &str,
) -> Result<(String, FiltersSpec), DslError> {
    let mut field: Option<String> = None;
    let mut keyed = false;
    // ALLOC: one range a range object, bounded by the body's recording.
    let mut ranges = Vec::new();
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
        if key == "script" {
            return Err(DslError::illegal("[ip_range] does not support scripts"));
        }
        if !KEYS.contains(&key) {
            return Err(DslError::xcontent(
                key_at,
                // ALLOC: error path; one message.
                &format!("[ip_range] unknown field [{key}]{}", suggest(key, KEYS)),
                None,
            ));
        }
        let accepted = match key {
            "field" => kind == Kind::String,
            "keyed" => matches!(kind, Kind::Bool | Kind::String),
            "ranges" => matches!(kind, Kind::StartArray | Kind::StartObject),
            // ALLOC: error path; one message.
            _ => {
                return Err(DslError::unsupported(&format!(
                    "the [ip_range] aggregation's [{key}]"
                )));
            }
        };
        if !accepted {
            return Err(DslError::xcontent(
                p.location(),
                // ALLOC: error path; one message.
                &format!(
                    "[ip_range] {key} doesn't support values of type: {}",
                    kind.name()
                ),
                None,
            ));
        }
        match key {
            // ALLOC: one field name an aggregation, bounded by the body's recording.
            "field" => field = Some(p.text().to_owned()),
            "keyed" => {
                keyed = bool_value(p).map_err(|cause| {
                    DslError::xcontent(
                        p.location(),
                        "[ip_range] failed to parse field [keyed]",
                        Some(cause),
                    )
                })?;
            }
            _ => parse_ranges(p, kind, &mut ranges)?,
        }
    }
    let field = field.ok_or_else(|| {
        DslError::illegal("Required one of fields [field, script], but none were specified. ")
    })?;
    if ranges.is_empty() {
        return Err(DslError::illegal(
            // ALLOC: error path; one message.
            format!("No [ranges] specified for the [{name}] aggregation"),
        ));
    }
    ranges.sort_by(compare);
    let mut spec = FiltersSpec {
        keyed,
        ..FiltersSpec::default()
    };
    for range in ranges {
        let from = range.from.map(|b| ip::format(&b));
        let to = range.to.map(|b| ip::format(&b));
        let key = range.key.unwrap_or_else(|| {
            // ALLOC: one key a range, bounded by the body's recording.
            format!(
                "{}-{}",
                from.as_deref().unwrap_or("*"),
                to.as_deref().unwrap_or("*")
            )
        });
        let query = Query::Range {
            // ALLOC: one field name a range, bounded by the body's recording.
            field: field.clone(),
            from: from.clone().map(Value::Str),
            to: to.clone().map(Value::Str),
            include_lower: true,
            include_upper: false,
            boost: 1.0,
            date: DateSpec::default(),
        };
        // ALLOC: one filter and its bounds a range, bounded by the body's recording.
        spec.filters.push((key, query));
        spec.bounds.push((from, to));
    }
    Ok((field, spec))
}

#[cfg(test)]
#[path = "ip_range_parse_tests.rs"]
mod tests;
