//! Tests of the mapping JSON reader and writer.
//!
//! Compiled only under `#[cfg(test)]` from the parent module.

use super::*;

#[test]
fn a_document_at_the_size_limit_is_read_and_one_past_it_is_not() {
    let mut text = b"{}".to_vec();
    text.resize(MAX_MAPPING_BYTES, b' ');
    assert_eq!(parse(&text).unwrap().to_json(), "{}");
    text.push(b' ');
    let e = parse(&text).unwrap_err();
    assert_eq!(e.reason, "the mapping is larger than its limit");
}

#[test]
fn a_duplicate_key_in_a_wide_object_is_found_once_it_closes() {
    let wide = |dups: &[(usize, usize)]| {
        let mut keys: Vec<String> = (0..100).map(|i| format!("k{i}")).collect();
        for &(at, of) in dups {
            keys[at] = format!("k{of}");
        }
        let members: Vec<String> = keys.iter().map(|k| format!("\"{k}\":1")).collect();
        format!("{{{}}}", members.join(","))
    };
    assert!(parse(wide(&[]).as_bytes()).is_ok());
    let e = parse(wide(&[(90, 3), (60, 50)]).as_bytes()).unwrap_err();
    assert_eq!(e.reason, "Duplicate field 'k50'");
    let e = parse(wide(&[(5, 1)]).as_bytes()).unwrap_err();
    assert_eq!(e.reason, "Duplicate field 'k1'");
    let e = parse(wide(&[(40, 33)]).as_bytes()).unwrap_err();
    assert_eq!(e.reason, "Duplicate field 'k33'");
}

#[test]
fn nesting_is_bounded_by_max_depth() {
    let nested = |n: usize| {
        let mut t = "[".repeat(n);
        t.push_str(&"]".repeat(n));
        t
    };
    assert!(parse(nested(MAX_DEPTH).as_bytes()).is_ok());
    assert!(parse(nested(MAX_DEPTH + 1).as_bytes()).is_err());
}

#[test]
fn control_characters_below_space_are_escaped() {
    let mut out = String::new();
    write_str(&mut out, "\u{1f} \u{0}");
    assert_eq!(out, "\"\\u001F \\u0000\"");
}

#[test]
fn java_doubles() {
    for (v, want) in [
        (1.5, "1.5"),
        (2.0, "2.0"),
        (1000.0, "1000.0"),
        (1e7, "1.0E7"),
        (1.25e10, "1.25E10"),
        (0.001, "0.001"),
        (0.0001, "1.0E-4"),
        (0.0123, "0.0123"),
        (-3.5, "-3.5"),
        (123456.789, "123456.789"),
        (0.1, "0.1"),
    ] {
        assert_eq!(java_double(v), want, "{v}");
    }
    assert_eq!(java_float(2.0), "2.0");
    assert_eq!(java_float(0.1), "0.1");
    assert_eq!(java_number("12"), "12");
    assert_eq!(java_number("1e3"), "1000.0");
}

#[test]
fn tree_keeps_order_and_refuses_duplicates() {
    let j = parse(br#"{"b":1,"a":[true,null,"x"],"c":{"d":1.5}}"#).unwrap();
    let Json::Obj(m) = &j else { panic!() };
    assert_eq!(
        m.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        ["b", "a", "c"]
    );
    assert_eq!(j.get("a").unwrap().java_string(), "[true, null, x]");
    assert_eq!(j.get("c").unwrap().java_string(), "{d=1.5}");
    let e = parse(br#"{"a":1,"a":2}"#).unwrap_err();
    assert!(e.reason.contains("Duplicate field 'a'"), "{e:?}");
    assert!(parse(b"{").is_err());
    assert!(parse(b"").is_err());
}
