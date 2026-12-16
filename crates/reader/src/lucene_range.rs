//! A range query on a numeric, date, text or keyword field.
//!
//! Ported from `RangeQueryBuilder.doToQuery`, `DateFieldType.rangeQuery` and
//! `StringFieldType.rangeQuery`
//! (server/src/main/java/org/opensearch/index/query/RangeQueryBuilder.java,
//! server/src/main/java/org/opensearch/index/mapper/DateFieldMapper.java,
//! server/src/main/java/org/opensearch/index/mapper/StringFieldType.java) at OpenSearch 3.10.0.

use lucene_search::Clause;
use lucene_search::extended_query::{
    ExtendedQuery, MultiTermQuery, MultiTermSource, PointRangeQuery, RewriteMethod, TermRangeQuery,
};

use crate::date::DateSpec;
use crate::date_math;
use crate::dsl::Value;
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, field_type, match_none, point, unsupported};
use crate::mapping::FieldType;
use crate::numbers;
use crate::numbers_decimal as decimal;

/// `DateFieldType.rangeQuery` over the default format.
pub(crate) fn date_range(
    cx: &QueryContext<'_>,
    field: &str,
    from: Option<&Value>,
    to: Option<&Value>,
    (include_lower, include_upper): (bool, bool),
    spec: DateSpec,
) -> Result<Clause, Failure> {
    // A bound computed from the time builds differently later.
    if [from, to]
        .into_iter()
        .flatten()
        .any(|v| v.text().trim_start().starts_with("now"))
    {
        cx.mark_volatile();
    }
    let formats = cx
        .mapping
        .get(field)
        .and_then(|f| f.fetch.date_format.as_deref());
    let lower = match from {
        Some(v) => {
            let (text, spec) = crate::date_bound::read(formats, v.text(), !include_lower, spec)?;
            date_math::lower_bound_with(&text, include_lower, cx.now_millis, spec)
                .map_err(|e| e.into_failure_in(&text, spec.format))?
        }
        None => i64::MIN,
    };
    let upper = match to {
        Some(v) => {
            let (text, spec) = crate::date_bound::read(formats, v.text(), include_upper, spec)?;
            date_math::upper_bound_with(&text, include_upper, cx.now_millis, spec)
                .map_err(|e| e.into_failure_in(&text, spec.format))?
        }
        None => i64::MAX,
    };
    if lower > upper {
        return Ok(match_none());
    }
    point(PointRangeQuery::long_range(field, &[lower], &[upper]))
}

/// `RangeQueryBuilder.doToQuery` for numeric, date and string fields, with the `format` and
/// `time_zone` the query names, which only a date field takes.
pub(crate) fn range_in(
    cx: &QueryContext<'_>,
    field: &str,
    from: Option<&Value>,
    to: Option<&Value>,
    (include_lower, include_upper): (bool, bool),
    spec: DateSpec,
) -> Result<Clause, Failure> {
    if let Some(f) = crate::lucene_normalized::of(cx, field) {
        if spec.named {
            // ALLOC: error path; one message.
            return Err(unsupported(&format!(
                "a [range] [format] or [time_zone] on the field [{field}], which is not a date"
            )));
        }
        let bound = |v: Option<&Value>| {
            v.map(|v| {
                crate::lucene_normalized::normalise(cx, field, f, &bound_text(v)).map(Value::Str)
            })
            .transpose()
        };
        let (from, to) = (bound(from)?, bound(to)?);
        return Ok(terms(
            field,
            from.as_ref(),
            to.as_ref(),
            include_lower,
            include_upper,
        ));
    }
    let Some(ty) = field_type(cx, field)? else {
        return Ok(match_none());
    };
    if spec.named && *ty != FieldType::Date {
        // ALLOC: error path; one message.
        return Err(unsupported(&format!(
            "a [range] [format] or [time_zone] on the field [{field}], which is not a date"
        )));
    }
    match ty {
        FieldType::Int { .. } => {
            match numbers::int_range(from, to, include_lower, include_upper)? {
                Some((l, u)) => point(PointRangeQuery::int_range(field, &[l], &[u])),
                None => Ok(match_none()),
            }
        }
        FieldType::Long => match numbers::long_range(from, to, include_lower, include_upper)? {
            Some((l, u)) => point(PointRangeQuery::long_range(field, &[l], &[u])),
            None => Ok(match_none()),
        },
        FieldType::Date => date_range(cx, field, from, to, (include_lower, include_upper), spec),
        FieldType::Double => match decimal::double_range(from, to, include_lower, include_upper)? {
            Some((l, u)) => point(decimal::double_points(field, l, u)),
            None => Ok(match_none()),
        },
        FieldType::Float => match decimal::float_range(from, to, include_lower, include_upper)? {
            Some((l, u)) => point(decimal::float_points(field, l, u)),
            None => Ok(match_none()),
        },
        FieldType::Scaled(bits) => {
            let factor = f64::from_bits(*bits);
            match decimal::scaled_range(from, to, include_lower, include_upper, factor)? {
                Some((l, u)) => point(PointRangeQuery::long_range(field, &[l], &[u])),
                None => Ok(match_none()),
            }
        }
        FieldType::HalfFloat => {
            match decimal::half_range(from, to, include_lower, include_upper)? {
                Some((l, u)) => point(decimal::half_points(field, l, u)),
                None => Ok(match_none()),
            }
        }
        FieldType::Ip => crate::ip_query::range(field, from, to, include_lower, include_upper),
        FieldType::Boolean => {
            crate::boolean_query::range(field, from, to, include_lower, include_upper)
        }
        FieldType::Text | FieldType::Keyword => {
            Ok(terms(field, from, to, include_lower, include_upper))
        }
        // `field_type` refuses both first, each with its own message.
        FieldType::GeoPoint | FieldType::Unsupported(_) => {
            // ALLOC: error path; one message.
            Err(unsupported(&format!(
                "a range query on the field [{field}]"
            )))
        }
        // `WildcardFieldMapper.rangeQuery` throws; a 400 here, not a 500.
        FieldType::Wildcard => Err(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!("Field [{field}] of type [wildcard] does not support range queries"),
        )),
    }
}

/// `StringFieldType.rangeQuery`: a `TermRangeQuery` over the field's terms,
/// constant-scored by the default rewrite. A bound is the text Java's
/// `toString` gives the value Jackson read, not analysed.
pub(crate) fn terms(
    field: &str,
    from: Option<&Value>,
    to: Option<&Value>,
    include_lower: bool,
    include_upper: bool,
) -> Clause {
    // ALLOC: one copy of each bound, once a range query.
    let bound = |v: Option<&Value>| v.map(|v| bound_text(v).into_bytes());
    // ALLOC: one box a range query.
    Clause::Extended(Box::new(ExtendedQuery::MultiTerm(MultiTermQuery::new(
        // ALLOC: the field name, once a range query.
        MultiTermSource::TermRange(TermRangeQuery::new(
            field,
            bound(from),
            bound(to),
            include_lower,
            include_upper,
        )),
        RewriteMethod::ConstantScoreBlended,
    ))))
}

/// `BytesRefs.toBytesRef(value)` of the object `parser.objectBytes()` read.
fn bound_text(v: &Value) -> String {
    match v {
        Value::Number(n) => oss_doc::mapping::json::java_number(n),
        // ALLOC: one copy of a bound, once a range query.
        other => other.text().to_owned(),
    }
}
