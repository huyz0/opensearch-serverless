//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;
use crate::search::SortValue;

#[test]
fn a_hit_names_the_fields_its_document_ignored() {
    let write = |names: &[&str]| {
        let names: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
        let mut out = Vec::new();
        write_ignored(&mut out, &names).expect("writes");
        String::from_utf8(out).expect("utf-8")
    };
    assert_eq!(write(&[]), "");
    assert_eq!(write(&["a"]), r#","_ignored":["a"]"#);
    assert_eq!(write(&["a", "b\"c"]), r#","_ignored":["a","b\"c"]"#);
}

fn float(f: f32) -> String {
    let mut out = Vec::new();
    write_java_float(&mut out, f).expect("writes");
    String::from_utf8(out).expect("utf-8")
}

fn id(bytes: &[u8]) -> String {
    let mut out = Vec::new();
    write_id(&mut out, bytes).expect("writes");
    String::from_utf8(out).expect("utf-8")
}

#[test]
fn floats_print_as_java_prints_them() {
    assert_eq!(float(1.0), "1.0");
    assert_eq!(float(0.0), "0.0");
    assert_eq!(float(-2.0), "-2.0");
    assert_eq!(float(0.526_957_87), "0.52695787");
    assert_eq!(float(1.239_934_2), "1.2399342");
    assert_eq!(float(0.001), "0.001");
    assert_eq!(float(9_999_999.0), "9999999.0");
    assert_eq!(float(1e7), "1.0E7");
    assert_eq!(float(1.5e-4), "1.5E-4");
    assert_eq!(float(-3.25e10), "-3.25E10");
    assert_eq!(float(f32::NAN), "NaN");
    assert_eq!(float(f32::INFINITY), "Infinity");
    assert_eq!(float(f32::NEG_INFINITY), "-Infinity");
}

#[test]
fn ids_decode_as_uid_decodes_them() {
    // `Uid.encodeId("1")`: numeric, one digit then the padding nibble.
    assert_eq!(id(&[0xfe, 0x1f]), "\"1\"");
    assert_eq!(id(&[0xfe, 0x12, 0x34]), "\"1234\"");
    assert_eq!(id(&[0xfe, 0x12, 0x3f]), "\"123\"");
    assert_eq!(id(&[0xff, b'a', b'"']), "\"a\\\"\"");
    // Base64 ids: "AAAA" decodes to three zero bytes; the escape byte
    // marks one whose first byte would read as a tag.
    assert_eq!(id(&[0, 0, 0]), "\"AAAA\"");
    assert_eq!(id(&[0xfd, 0xfb, 0xff]), "\"-_8\"");
    assert_eq!(id(&[0x4d, 0x61]), "\"TWE\"");
    assert_eq!(id(&[0x4d]), "\"TQ\"");
    assert_eq!(id(&[]), "\"\"");
}

#[test]
fn the_visitor_keeps_only_the_id_and_the_source() {
    let mut granted = Vec::new();
    let mut grant = |n| {
        granted.push(n);
        Ok(())
    };
    let mut s = Stored::new(&mut grant);
    s.id_field = Some(0);
    s.source_field = Some(1);
    assert!(matches!(s.needs_field(0), Ok(VisitStatus::Yes)));
    assert!(matches!(s.needs_field(1), Ok(VisitStatus::Yes)));
    assert!(matches!(s.needs_field(2), Ok(VisitStatus::No)));
    s.binary_field(0, b"id").expect("id");
    s.binary_field(1, b"{}").expect("source");
    assert_eq!(
        (s.id.as_slice(), s.source.as_slice()),
        (&b"id"[..], &b"{}"[..])
    );
    s.binary_field(1, b"{1}").expect("source");
    s.binary_field(1, b"{}").expect("a shorter source fits");
    drop(s);
    assert_eq!(granted, [2, 2, 1], "each buffer grows by what was granted");
}

#[test]
fn a_refused_reservation_copies_nothing_and_is_kept() {
    let mut refuse = |_| Err(io::Error::other("pool full"));
    let mut s = Stored::new(&mut refuse);
    s.source_field = Some(1);
    s.binary_field(1, b"{}").expect("visits");
    assert!(s.source.is_empty());
    assert_eq!(
        s.refused.map(|e| e.to_string()).as_deref(),
        Some("pool full")
    );
}

#[test]
fn a_sort_value_that_is_not_finite_is_a_string() {
    let mut out = Vec::new();
    write_sort(
        &mut out,
        &[
            SortValue::Double(f64::INFINITY),
            SortValue::Double(1.5),
            SortValue::Float(f32::NEG_INFINITY),
            SortValue::Score(f32::NAN),
            SortValue::Long(3),
        ],
    )
    .expect("writes");
    assert_eq!(
        String::from_utf8(out).expect("utf8"),
        r#","sort":["Infinity",1.5,"-Infinity","NaN",3]"#
    );
}

#[test]
fn matched_queries_are_a_list_or_a_map_of_scores() {
    let matched = [("a".to_owned(), 1.5f32), ("b".to_owned(), f32::INFINITY)];
    let text = |scores| {
        let mut out = Vec::new();
        super::values::write_matched(&mut out, &matched, scores).expect("writes");
        String::from_utf8(out).expect("utf8")
    };
    assert_eq!(text(false), r#","matched_queries":["a","b"]"#);
    assert_eq!(text(true), r#","matched_queries":{"a":1.5,"b":"Infinity"}"#);
}
