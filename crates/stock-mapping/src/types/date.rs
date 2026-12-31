//! `DateFieldMapper` for `date` and `date_nanos`.
//!
//! A `format` or `print_format` is checked as `DateFormatter.forPattern`
//! would read it only as far as this port knows the formats: every built-in
//! name, and the `java.time` patterns `oss-doc` reads. The port only stores
//! and compares formats and locales, so one Java already took for the index
//! is carried as given; anything else is refused as unsupported, since Java
//! may well accept it.

use oss_doc::mapping::Pattern;
use oss_doc::mapping::json::Json;

use crate::ctx::IndexContext;
use crate::error::{Failure, Result};
use crate::field::TypeDef;
use crate::param::{BOOST, DOC_VALUES, INDEX, META, Param, STORE, Val, parse_bool, parse_str};
use crate::types::basic::{IGNORE_MALFORMED, NULL_STRING};

/// `FormatNames`: each built-in format's snake-case and camel-case name.
const NAMED: &[&str] = &[
    "iso8601",
    "rfc3339_lenient",
    "date",
    "hour",
    "time",
    "week_year",
    "weekyear",
    "year",
    "epoch_second",
    "epoch_millis",
    "epoch_micros",
    "basic_date",
    "basicDate",
    "basic_date_time",
    "basicDateTime",
    "basic_date_time_no_millis",
    "basicDateTimeNoMillis",
    "basic_ordinal_date",
    "basicOrdinalDate",
    "basic_ordinal_date_time",
    "basicOrdinalDateTime",
    "basic_ordinal_date_time_no_millis",
    "basicOrdinalDateTimeNoMillis",
    "basic_time",
    "basicTime",
    "basic_time_no_millis",
    "basicTimeNoMillis",
    "basic_t_time",
    "basicTTime",
    "basic_t_time_no_millis",
    "basicTTimeNoMillis",
    "basic_week_date",
    "basicWeekDate",
    "basic_week_date_time",
    "basicWeekDateTime",
    "basic_week_date_time_no_millis",
    "basicWeekDateTimeNoMillis",
    "date_hour",
    "dateHour",
    "date_hour_minute",
    "dateHourMinute",
    "date_hour_minute_second",
    "dateHourMinuteSecond",
    "date_hour_minute_second_fraction",
    "dateHourMinuteSecondFraction",
    "date_hour_minute_second_millis",
    "dateHourMinuteSecondMillis",
    "date_optional_time",
    "dateOptionalTime",
    "date_time",
    "dateTime",
    "date_time_no_millis",
    "dateTimeNoMillis",
    "hour_minute",
    "hourMinute",
    "hour_minute_second",
    "hourMinuteSecond",
    "hour_minute_second_fraction",
    "hourMinuteSecondFraction",
    "hour_minute_second_millis",
    "hourMinuteSecondMillis",
    "ordinal_date",
    "ordinalDate",
    "ordinal_date_time",
    "ordinalDateTime",
    "ordinal_date_time_no_millis",
    "ordinalDateTimeNoMillis",
    "time_no_millis",
    "timeNoMillis",
    "t_time",
    "tTime",
    "t_time_no_millis",
    "tTimeNoMillis",
    "week_date",
    "weekDate",
    "week_date_time",
    "weekDateTime",
    "week_date_time_no_millis",
    "weekDateTimeNoMillis",
    "weekyear_week",
    "weekyearWeek",
    "weekyear_week_day",
    "weekyearWeekDay",
    "year_month",
    "yearMonth",
    "year_month_day",
    "yearMonthDay",
    "strict_basic_week_date",
    "strictBasicWeekDate",
    "strict_basic_week_date_time",
    "strictBasicWeekDateTime",
    "strict_basic_week_date_time_no_millis",
    "strictBasicWeekDateTimeNoMillis",
    "strict_date",
    "strictDate",
    "strict_date_hour",
    "strictDateHour",
    "strict_date_hour_minute",
    "strictDateHourMinute",
    "strict_date_hour_minute_second",
    "strictDateHourMinuteSecond",
    "strict_date_hour_minute_second_fraction",
    "strictDateHourMinuteSecondFraction",
    "strict_date_hour_minute_second_millis",
    "strictDateHourMinuteSecondMillis",
    "strict_date_optional_time",
    "strictDateOptionalTime",
    "strict_date_optional_time_nanos",
    "strictDateOptionalTimeNanos",
    "strict_date_time",
    "strictDateTime",
    "strict_date_time_no_millis",
    "strictDateTimeNoMillis",
    "strict_hour",
    "strictHour",
    "strict_hour_minute",
    "strictHourMinute",
    "strict_hour_minute_second",
    "strictHourMinuteSecond",
    "strict_hour_minute_second_fraction",
    "strictHourMinuteSecondFraction",
    "strict_hour_minute_second_millis",
    "strictHourMinuteSecondMillis",
    "strict_ordinal_date",
    "strictOrdinalDate",
    "strict_ordinal_date_time",
    "strictOrdinalDateTime",
    "strict_ordinal_date_time_no_millis",
    "strictOrdinalDateTimeNoMillis",
    "strict_time",
    "strictTime",
    "strict_time_no_millis",
    "strictTimeNoMillis",
    "strict_t_time",
    "strictTTime",
    "strict_t_time_no_millis",
    "strictTTimeNoMillis",
    "strict_week_date",
    "strictWeekDate",
    "strict_week_date_time",
    "strictWeekDateTime",
    "strict_week_date_time_no_millis",
    "strictWeekDateTimeNoMillis",
    "strict_weekyear",
    "strictWeekyear",
    "strict_weekyear_week",
    "strictWeekyearWeek",
    "strict_weekyear_week_day",
    "strictWeekyearWeekDay",
    "strict_year",
    "strictYear",
    "strict_year_month",
    "strictYearMonth",
    "strict_year_month_day",
    "strictYearMonthDay",
];

/// The default `format` (`LEGACY_DEFAULT_DATE_TIME_FORMATTER`, the
/// formatter-caching feature flag being off).
pub(crate) const DEFAULT_FORMAT: &str = "strict_date_optional_time||epoch_millis";

/// The default `print_format`: the first of the default formats.
const DEFAULT_PRINT_FORMAT: &str = "strict_date_optional_time";

/// Whether this port knows every `||` part of `format` as a format Java reads.
pub(crate) fn known_format(format: &str) -> bool {
    let format = format.strip_prefix('8').unwrap_or(format);
    !format.is_empty()
        && format
            .split("||")
            .all(|part| NAMED.contains(&part) || Pattern::parse(part).is_some())
}

fn check_format(ctx: &IndexContext, v: &Val, what: &str) -> Result<()> {
    match v.str() {
        Some(f) if !known_format(f) && !ctx.trusts(f) => {
            Err(Failure::unsupported(format_args!("the date {what} [{f}]")))
        }
        _ => Ok(()),
    }
}

/// `LocaleUtils.parse`: the root locale (`""` or `root`), or one Java
/// already took for the index, which it writes back as read.
fn parse_locale(ctx: &IndexContext, _: &str, n: &Json) -> Result<Val> {
    match crate::node::text(n).as_str() {
        // ALLOC: none; an empty string does not allocate.
        "" | "root" | "ROOT" => Ok(Val::Str(Some(String::new()))),
        other if ctx.trusts(other) => Ok(Val::Str(Some(other.to_owned()))),
        other => Err(Failure::unsupported(format_args!(
            "the date locale [{other}]"
        ))),
    }
}

const FORMAT: usize = 4;
const PRINT_FORMAT: usize = 5;

const PARAMS: &[Param] = &[
    INDEX,
    DOC_VALUES,
    STORE,
    Param::new("skip_list", |_, _| Val::Bool(false), parse_bool),
    Param::new(
        "format",
        |_, _| Val::Str(Some(DEFAULT_FORMAT.into())),
        parse_str,
    ),
    Param::new(
        "print_format",
        |_, _| Val::Str(Some(DEFAULT_PRINT_FORMAT.into())),
        parse_str,
    )
    .nullable(),
    // ALLOC: none; an empty string does not allocate.
    Param::new("locale", |_, _| Val::Str(Some(String::new())), parse_locale),
    NULL_STRING,
    IGNORE_MALFORMED,
    BOOST,
    META,
];

/// `buildFormatter`: the formats must parse.
fn build(ctx: &IndexContext, _: &str, values: &[Val]) -> Result<()> {
    check_format(ctx, &values[FORMAT], "format")?;
    check_format(ctx, &values[PRINT_FORMAT], "print_format")
}

/// `date`.
pub(crate) static DATE: TypeDef = TypeDef {
    name: "date",
    params: PARAMS,
    order: None,
    build: Some(build),
    extra_fields: super::none,
};

/// `date_nanos`.
pub(crate) static DATE_NANOS: TypeDef = TypeDef {
    name: "date_nanos",
    params: PARAMS,
    order: None,
    build: Some(build),
    extra_fields: super::none,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_this_port_knows_are_named_or_read_patterns() {
        assert!(known_format(DEFAULT_FORMAT));
        assert!(known_format("8yyyy-MM-dd||epoch_second"));
        assert!(known_format("strictYearMonthDay"));
        assert!(!known_format("yyyy-MM-dd||"));
        assert!(!known_format(""));
        assert!(!known_format("EEE, dd MMM yyyy"));
        let mut ctx = IndexContext::from_settings("i", []).unwrap();
        assert!(check_format(&ctx, &Val::Str(None), "print_format").is_ok());
        let custom = Val::Str(Some("EEE, dd MMM yyyy".into()));
        assert!(check_format(&ctx, &custom, "format").is_err());
        ctx.trust_strings_of(
            &oss_doc::mapping::json::parse(br#"{"a":{"format":"EEE, dd MMM yyyy"}}"#).unwrap(),
        );
        assert!(check_format(&ctx, &custom, "format").is_ok());
    }
}
