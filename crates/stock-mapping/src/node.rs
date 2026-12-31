//! A mapping's JSON as `XContentHelper.convertToMap` hands it to the type
//! parsers (members in order), and `XContentMapValues`' reads of a node:
//! `nodeBooleanValue`, `nodeIntegerValue`, `nodeFloatValue`,
//! `nodeStringValue` and `Object.toString`.

use oss_doc::mapping::json::{Json, is_integral};

use crate::error::{Failure, Kind, Result};

/// An object's members, in order, as the parsers consume them.
pub(crate) type Members = Vec<(String, Json)>;

/// The value as Java's `Object.toString` prints it.
pub(crate) fn text(node: &Json) -> String {
    node.java_string()
}

/// `node.toString()` where Java has no null check: a `null` would throw a
/// `NullPointerException` the port does not imitate, so it is refused.
pub(crate) fn string(node: &Json, what: &str) -> Result<String> {
    match node {
        Json::Null => Err(Failure::unsupported(format_args!("a null [{what}]"))),
        other => Ok(text(other)),
    }
}

/// `Booleans.parseBoolean(node.toString())`: only `true` and `false`.
pub(crate) fn boolean(node: &Json) -> Result<bool> {
    let s = string(node, "boolean")?;
    match s.as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        // ALLOC: error path; one message.
        _ => Err(Failure::illegal(format!(
            "Failed to parse value [{s}] as only [true] or [false] are allowed."
        ))),
    }
}

/// `nodeBooleanValue(node, name)`: a refusal names the parameter.
pub(crate) fn boolean_named(node: &Json, name: &str) -> Result<bool> {
    boolean(node).map_err(|e| {
        if e.kind == Kind::Unsupported {
            return e;
        }
        // ALLOC: error path; one message.
        e.wrapped(
            Kind::IllegalArgument,
            format!("Could not convert [{name}] to boolean"),
        )
    })
}

/// `nodeIntegerValue`: a number must be an exact `int`, a string is
/// `Integer.parseInt`.
pub(crate) fn integer(node: &Json) -> Result<i32> {
    match node {
        // Past an `int`, or not integral (a fraction or an exponent), Java
        // truncates or overflows; neither is ported.
        Json::Num(t) => t
            .trim_start_matches('+')
            .parse::<i32>()
            .map_err(|_| Failure::unsupported(format_args!("an integer parameter of [{t}]"))),
        _ => {
            let s = text(node);
            s.parse::<i32>().map_err(|_| number_format(&s))
        }
    }
}

/// `nodeFloatValue`: a number's `floatValue()`, a string is `Float.parseFloat`.
pub(crate) fn float(node: &Json) -> Result<f32> {
    match node {
        #[allow(clippy::cast_possible_truncation)]
        Json::Num(t) => Ok(parse_f64(t)? as f32),
        Json::Str(s) => java_parse_float(s).map(|v| {
            #[allow(clippy::cast_possible_truncation)]
            let f = v as f32;
            f
        }),
        _ => Err(number_format(&text(node))),
    }
}

/// `nodeDoubleValue`: a number's `doubleValue()`, a string is `Double.parseDouble`.
pub(crate) fn double(node: &Json) -> Result<f64> {
    match node {
        Json::Num(t) => parse_f64(t),
        Json::Str(s) => java_parse_float(s),
        _ => Err(number_format(&text(node))),
    }
}

fn parse_f64(t: &str) -> Result<f64> {
    t.parse::<f64>().map_err(|_| number_format(t))
}

/// `Double.parseDouble`: Java's decimal grammar (a sign, digits with an
/// optional point and exponent, an optional `f`/`d` suffix), `NaN` and
/// `Infinity`, after trimming. Hexadecimal floats are refused as
/// unsupported.
fn java_parse_float(s: &str) -> Result<f64> {
    let trimmed = s.trim_matches(|c: char| c <= ' ');
    if trimmed.is_empty() {
        return Err(Failure::new(Kind::NumberFormat, "empty String"));
    }
    let (negative, unsigned) = match trimmed.as_bytes()[0] {
        b'-' => (true, &trimmed[1..]),
        b'+' => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    let magnitude = match unsigned {
        "NaN" => f64::NAN,
        "Infinity" => f64::INFINITY,
        _ if unsigned.starts_with("0x") || unsigned.starts_with("0X") => {
            return Err(Failure::unsupported(format_args!("the number [{s}]")));
        }
        _ => {
            let body = unsigned
                .strip_suffix(['f', 'F', 'd', 'D'])
                .unwrap_or(unsigned);
            if !java_decimal(body) {
                return Err(number_format(s));
            }
            body.parse::<f64>().map_err(|_| number_format(s))?
        }
    };
    Ok(if negative { -magnitude } else { magnitude })
}

/// What `Double.parseDouble` takes of an unsigned body that Rust's own
/// parse would also take: digits, a point and an exponent only (Rust's
/// parse alone also takes `inf`, `nan` and a second sign).
fn java_decimal(body: &str) -> bool {
    !body.starts_with(['+', '-'])
        && body
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
}

/// `NumberFormatException.forInputString`.
pub(crate) fn number_format(s: &str) -> Failure {
    // ALLOC: error path; one message.
    Failure::new(Kind::NumberFormat, format!("For input string: \"{s}\""))
}

/// The members of an object node, or `None`.
pub(crate) fn members(node: &Json) -> Option<&Members> {
    match node {
        Json::Obj(m) => Some(m),
        _ => None,
    }
}

/// Runs `take` over each member in order, removing those it takes;
/// stops at its first failure.
pub(crate) fn take_each(
    members: &mut Members,
    mut take: impl FnMut(&str, &Json) -> Result<bool>,
) -> Result<()> {
    let mut failed = None;
    members.retain(|(key, value)| {
        if failed.is_some() {
            return true;
        }
        match take(key, value) {
            Ok(taken) => !taken,
            Err(e) => {
                failed = Some(e);
                true
            }
        }
    });
    failed.map_or(Ok(()), Err)
}

/// Removes and returns the member `key`.
pub(crate) fn take(members: &mut Members, key: &str) -> Option<Json> {
    let at = members.iter().position(|(k, _)| k == key)?;
    Some(members.remove(at).1)
}

/// The member `key`, left in place.
pub(crate) fn get<'a>(members: &'a Members, key: &str) -> Option<&'a Json> {
    members.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// `DocumentMapperParser.checkNoRemainingFields`: what no parser took is
/// refused, each as ` [key : value]`.
pub(crate) fn check_no_remaining(members: &Members, message: &str) -> Result<()> {
    if members.is_empty() {
        return Ok(());
    }
    // ALLOC: error path; the message lists the members left.
    let mut out = String::from(message);
    for (k, v) in members {
        out.push_str(" [");
        out.push_str(k);
        out.push_str(" : ");
        out.push_str(&text(v));
        out.push(']');
    }
    Err(Failure::parsing(out))
}

/// `check_no_remaining` for a field: "Mapping definition for \[name\] has
/// unsupported parameters: ".
pub(crate) fn check_field_remaining(name: &str, members: &Members) -> Result<()> {
    // ALLOC: error path only when members remain; the prefix is short.
    check_no_remaining(
        members,
        &format!("Mapping definition for [{name}] has unsupported parameters: "),
    )
}

/// Java's `Class.getSimpleName` of the value Jackson reads for `node`.
pub(crate) fn class_name(node: &Json) -> &'static str {
    match node {
        Json::Null => "null",
        Json::Bool(_) => "Boolean",
        Json::Num(t) if is_integral(t) => match t.trim_start_matches('+').parse::<i64>() {
            Ok(v) if i32::try_from(v).is_ok() => "Integer",
            Ok(_) => "Long",
            Err(_) => "BigInteger",
        },
        Json::Num(_) => "Double",
        Json::Str(_) => "String",
        Json::Arr(_) => "ArrayList",
        Json::Obj(_) => "LinkedHashMap",
    }
}

/// Java's `Class.getName` of the value Jackson reads for `node`.
pub(crate) fn class_full_name(node: &Json) -> String {
    let simple = class_name(node);
    let package = match simple {
        "ArrayList" | "LinkedHashMap" => "java.util",
        "BigInteger" => "java.math",
        _ => "java.lang",
    };
    // ALLOC: error path; one class name.
    format!("{package}.{simple}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_doc::mapping::json::parse;

    fn j(s: &str) -> Json {
        parse(s.as_bytes()).unwrap()
    }

    #[test]
    fn booleans_take_only_true_and_false_as_text() {
        assert!(boolean(&j("true")).unwrap());
        assert!(!boolean(&j("\"false\"")).unwrap());
        let e = boolean_named(&j("1"), "x.enabled").unwrap_err();
        assert_eq!(e.message, "Could not convert [x.enabled] to boolean");
        assert_eq!(
            e.cause.unwrap().message,
            "Failed to parse value [1] as only [true] or [false] are allowed."
        );
    }

    #[test]
    fn integers_floats_and_doubles_read_as_java_does() {
        assert_eq!(integer(&j("256")).unwrap(), 256);
        assert_eq!(integer(&j("\"12\"")).unwrap(), 12);
        assert_eq!(
            integer(&j("\"x\"")).unwrap_err().message,
            "For input string: \"x\""
        );
        assert_eq!(integer(&j("1.5")).unwrap_err().kind, Kind::Unsupported);
        assert_eq!(
            integer(&j("99999999999")).unwrap_err().kind,
            Kind::Unsupported
        );
        assert!((float(&j("2")).unwrap() - 2.0).abs() < f32::EPSILON);
        assert!((float(&j("\"2.5\"")).unwrap() - 2.5).abs() < f32::EPSILON);
        assert!((double(&j("\" 3 \"")).unwrap() - 3.0).abs() < f64::EPSILON);
        assert!(double(&j("\"NaN\"")).unwrap().is_nan());
        assert!(double(&j("\"-Infinity\"")).unwrap().is_infinite());
        assert_eq!(double(&j("\"\"")).unwrap_err().message, "empty String");
        assert_eq!(double(&j("\"0x1p3\"")).unwrap_err().kind, Kind::Unsupported);
        assert!((double(&j("\" 1.5f \"")).unwrap() - 1.5).abs() < f64::EPSILON);
        assert_eq!(
            double(&j("\"1.5.2\"")).unwrap_err().kind,
            Kind::NumberFormat
        );
        assert_eq!(double(&j("\"inf\"")).unwrap_err().kind, Kind::NumberFormat);
        assert_eq!(double(&j("\"1e\"")).unwrap_err().kind, Kind::NumberFormat);
        assert_eq!(double(&j("\".\"")).unwrap_err().kind, Kind::NumberFormat);
        assert!(double(&j("\"-Infinity\"")).unwrap() < 0.0);
        assert_eq!(double(&j("\"abc\"")).unwrap_err().kind, Kind::NumberFormat);
        for refused in ["inf", "-infinity", "nan", "+-1", "-+1", "1e5x"] {
            let text = format!("\"{refused}\"");
            assert_eq!(
                double(&j(&text)).unwrap_err().kind,
                Kind::NumberFormat,
                "{refused}"
            );
        }
        assert_eq!(double(&j("\"+1.5\"")).unwrap(), 1.5);
        assert_eq!(double(&j("\" 1.5e-1d \"")).unwrap(), 0.15);
        assert_eq!(double(&j("\".5E+1\"")).unwrap(), 5.0);
        assert_eq!(double(&j("true")).unwrap_err().kind, Kind::NumberFormat);
        assert_eq!(float(&j("[]")).unwrap_err().kind, Kind::NumberFormat);
    }

    #[test]
    fn remaining_members_are_listed_as_java_prints_them() {
        let Json::Obj(m) = j(r#"{"a":{"b":[1,2.5]},"c":"d"}"#) else {
            panic!()
        };
        let e = check_field_remaining("f", &m).unwrap_err();
        assert_eq!(
            e.message,
            "Mapping definition for [f] has unsupported parameters:  [a : {b=[1, 2.5]}] [c : d]"
        );
        assert!(check_field_remaining("f", &Vec::new()).is_ok());
    }

    #[test]
    fn class_names_follow_jacksons_reads() {
        let names: Vec<_> = [
            "null",
            "true",
            "1",
            "3000000000",
            "99999999999999999999",
            "1.5",
            "\"s\"",
            "[]",
            "{}",
        ]
        .iter()
        .map(|s| class_name(&j(s)))
        .collect();
        assert_eq!(
            names,
            [
                "null",
                "Boolean",
                "Integer",
                "Long",
                "BigInteger",
                "Double",
                "String",
                "ArrayList",
                "LinkedHashMap"
            ]
        );
    }

    #[test]
    fn members_are_taken_and_read() {
        let Json::Obj(mut m) = j(r#"{"a":1,"b":2}"#) else {
            panic!()
        };
        assert_eq!(get(&m, "b"), Some(&Json::Num("2".into())));
        assert_eq!(take(&mut m, "a"), Some(Json::Num("1".into())));
        assert_eq!(take(&mut m, "a"), None);
        assert!(members(&Json::Null).is_none());
        assert_eq!(class_full_name(&j("[]")), "java.util.ArrayList");
        assert_eq!(class_full_name(&j("\"s\"")), "java.lang.String");
        assert_eq!(
            class_full_name(&j("99999999999999999999")),
            "java.math.BigInteger"
        );
    }
}
