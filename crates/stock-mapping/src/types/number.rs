//! `NumberFieldMapper` and its `NumberType`s' parse of a `null_value`.

use oss_doc::mapping::json::{Json, is_integral, java_double, java_float};

use crate::ctx::IndexContext;
use crate::error::{Failure, Result};
use crate::field::TypeDef;
use crate::param::{DOC_VALUES, INDEX, META, Param, STORE, Val, explicit, parse_bool};
use crate::types::basic::IGNORE_MALFORMED;

/// A `NumberType`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Byte,
    Short,
    Integer,
    Long,
    UnsignedLong,
    HalfFloat,
    Float,
    Double,
}

impl Kind {
    /// The integer bounds, and the article Java's message uses.
    fn bounds(self) -> Option<(f64, f64, &'static str)> {
        Some(match self {
            Self::Byte => (-128.0, 127.0, "a byte"),
            Self::Short => (-32768.0, 32767.0, "a short"),
            Self::Integer => (-2_147_483_648.0, 2_147_483_647.0, "an integer"),
            _ => return None,
        })
    }
}

/// Java's `toString` of the value Jackson read.
fn shown(n: &Json) -> String {
    crate::node::text(n)
}

/// `objectToDouble`: a number's `doubleValue`, else `Double.parseDouble`.
fn to_double(n: &Json) -> Result<f64> {
    crate::node::double(n)
}

/// `NumberType.parse(value, false)` for a `null_value`, as the text
/// `XContentBuilder` writes the parsed number in.
fn parse_number(kind: Kind, n: &Json) -> Result<String> {
    if let Some((min, max, what)) = kind.bounds() {
        let d = to_double(n)?;
        if d < min || d > max {
            // ALLOC: error path; one message.
            return Err(Failure::illegal(format!(
                "Value [{}] is out of range for {what}",
                shown(n)
            )));
        }
        if d % 1.0 != 0.0 {
            // ALLOC: error path; one message.
            return Err(Failure::illegal(format!(
                "Value [{}] has a decimal part",
                shown(n)
            )));
        }
        #[allow(clippy::cast_possible_truncation)]
        let v = d as i64;
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        return Ok(v.to_string());
    }
    match kind {
        Kind::Long | Kind::UnsignedLong => parse_long(kind, n),
        Kind::Double => {
            let d = to_double(n)?;
            if !d.is_finite() {
                // ALLOC: error path; one message.
                return Err(Failure::illegal(format!(
                    "[double] supports only finite values, but got [{}]",
                    java_double(d)
                )));
            }
            Ok(java_double(d))
        }
        _ => {
            #[allow(clippy::cast_possible_truncation)]
            let f = crate::node::float(n)?;
            let name = if kind == Kind::HalfFloat {
                "half_float"
            } else {
                "float"
            };
            let finite = f.is_finite() && (kind != Kind::HalfFloat || f.abs() < 65520.0);
            if !finite {
                // ALLOC: error path; one message.
                return Err(Failure::illegal(format!(
                    "[{name}] supports only finite values, but got [{}]",
                    java_float(f)
                )));
            }
            Ok(java_float(f))
        }
    }
}

/// `objectToLong` and `objectToUnsignedLong`, for integers as written; a
/// decimal or a number past `long` is refused as unsupported.
fn parse_long(kind: Kind, n: &Json) -> Result<String> {
    let text = match n {
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        Json::Num(t) if is_integral(t) => t.trim_start_matches('+').to_owned(),
        Json::Str(s)
            if !s.is_empty()
                && s.trim_start_matches('-')
                    .bytes()
                    .all(|b| b.is_ascii_digit()) =>
        {
            s.clone()
        }
        _ => {
            return Err(Failure::unsupported(format_args!(
                "the null_value [{}]",
                shown(n)
            )));
        }
    };
    let ok = match kind {
        Kind::Long => text.parse::<i64>().is_ok(),
        _ => text.parse::<u64>().is_ok(),
    };
    if !ok {
        return Err(Failure::unsupported(format_args!(
            "the null_value [{}]",
            shown(n)
        )));
    }
    Ok(text)
}

macro_rules! number_type {
    ($stat:ident, $params:ident, $name:literal, $kind:expr, $parse:ident) => {
        fn $parse(_: &IndexContext, _: &str, n: &Json) -> Result<Val> {
            Ok(Val::Number(match n {
                Json::Null => None,
                other => Some(parse_number($kind, other)?),
            }))
        }

        const $params: &[Param] = &[
            INDEX,
            DOC_VALUES,
            STORE,
            Param::new("skip_list", |_, _| Val::Bool(false), parse_bool),
            IGNORE_MALFORMED,
            explicit("coerce", |c, _| Val::Explicit(c.coerce, false)),
            Param::new("null_value", |_, _| Val::Number(None), $parse).nullable(),
            META,
        ];

        #[doc = concat!("`", $name, "`.")]
        pub(crate) static $stat: TypeDef = TypeDef {
            name: $name,
            params: $params,
            order: None,
            build: None,
            extra_fields: super::none,
        };
    };
}

number_type!(BYTE, BYTE_PARAMS, "byte", Kind::Byte, parse_byte);
number_type!(SHORT, SHORT_PARAMS, "short", Kind::Short, parse_short);
number_type!(
    INTEGER,
    INTEGER_PARAMS,
    "integer",
    Kind::Integer,
    parse_integer
);
number_type!(LONG, LONG_PARAMS, "long", Kind::Long, parse_long_null);
number_type!(
    UNSIGNED_LONG,
    UNSIGNED_LONG_PARAMS,
    "unsigned_long",
    Kind::UnsignedLong,
    parse_unsigned_long
);
number_type!(
    HALF_FLOAT,
    HALF_FLOAT_PARAMS,
    "half_float",
    Kind::HalfFloat,
    parse_half_float
);
number_type!(FLOAT, FLOAT_PARAMS, "float", Kind::Float, parse_float_null);
number_type!(
    DOUBLE,
    DOUBLE_PARAMS,
    "double",
    Kind::Double,
    parse_double_null
);

#[cfg(test)]
mod tests {
    use super::*;
    use oss_doc::mapping::json::parse;

    fn p(kind: Kind, s: &str) -> Result<String> {
        parse_number(kind, &parse(s.as_bytes()).unwrap())
    }

    #[test]
    fn integers_are_range_checked_and_lose_no_digits() {
        assert_eq!(p(Kind::Byte, "5").unwrap(), "5");
        assert_eq!(p(Kind::Short, "\"7\"").unwrap(), "7");
        assert_eq!(p(Kind::Integer, "2.0").unwrap(), "2");
        assert_eq!(
            p(Kind::Byte, "300").unwrap_err().message,
            "Value [300] is out of range for a byte"
        );
        assert_eq!(
            p(Kind::Short, "-40000").unwrap_err().message,
            "Value [-40000] is out of range for a short"
        );
        assert_eq!(
            p(Kind::Integer, "1.5").unwrap_err().message,
            "Value [1.5] has a decimal part"
        );
        assert_eq!(
            p(Kind::Long, "9007199254740993").unwrap(),
            "9007199254740993"
        );
        assert_eq!(p(Kind::Long, "\"-12\"").unwrap(), "-12");
        assert_eq!(
            p(Kind::Long, "1.5").unwrap_err().kind,
            crate::error::Kind::Unsupported
        );
        assert_eq!(
            p(Kind::Long, "99999999999999999999").unwrap_err().kind,
            crate::error::Kind::Unsupported
        );
        assert_eq!(
            p(Kind::UnsignedLong, "18446744073709551615").unwrap(),
            "18446744073709551615"
        );
        assert!(p(Kind::UnsignedLong, "-1").is_err());
    }

    #[test]
    fn floats_print_as_java_and_refuse_infinities() {
        assert_eq!(p(Kind::Float, "1.5").unwrap(), "1.5");
        assert_eq!(p(Kind::Double, "\"2\"").unwrap(), "2.0");
        assert_eq!(p(Kind::HalfFloat, "3").unwrap(), "3.0");
        assert_eq!(
            p(Kind::HalfFloat, "70000").unwrap_err().message,
            "[half_float] supports only finite values, but got [70000.0]"
        );
        assert_eq!(
            p(Kind::Float, "\"Infinity\"").unwrap_err().message,
            "[float] supports only finite values, but got [Infinity]"
        );
        assert_eq!(
            p(Kind::Double, "\"NaN\"").unwrap_err().message,
            "[double] supports only finite values, but got [NaN]"
        );
    }
}
