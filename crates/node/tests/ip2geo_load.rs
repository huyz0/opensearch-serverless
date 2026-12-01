//! The ip2geo CSV load: a datasource file to range tables and back.

// ARITH: test offsets are small and built from fixed inputs.
#![allow(clippy::arithmetic_side_effects)]

use oss_node::ip2geo::{Index, LoadError, build, scan};

const FILE: &str = "cidr,country_iso_code,city_name,location\n\
1.0.0.0/24,AU,Brisbane,\"-27.47,153.02\"\n\
1.0.1.0/24,CN,\"Fuzhou, Fujian\",\"26.06,119.31\"\n\
\n\
2001:200::/32,JP,\"Tokyo \"\"Edo\"\"\",\n\
2001:300::/32,JP,Osaka,\"34.69,135.50\"\n";

fn load(text: &str) -> (oss_node::ip2geo::Schema, Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let schema = scan(text.as_bytes()).expect("scan");
    let (mut r4, mut r6) = (Vec::new(), Vec::new());
    let loaded = build(
        text.as_bytes(),
        &schema,
        &mut |c| r4.extend_from_slice(c),
        &mut |c| r6.extend_from_slice(c),
    )
    .expect("build");
    (schema, loaded.v4, r4, loaded.v6, r6)
}

fn find(index: &[u8], records: &[u8], addr: u128) -> Option<Vec<u8>> {
    let index = Index::parse(index).expect("index");
    let span = index.span(addr);
    let (from, len) = span.bytes(&index.layout());
    let (from, len) = (
        usize::try_from(from).unwrap(),
        usize::try_from(len).unwrap(),
    );
    index
        .find(addr, span, &records[from..from + len])
        .expect("find")
        .map(<[u8]>::to_vec)
}

fn err(text: &str) -> LoadError {
    match scan(text.as_bytes()) {
        Err(e) => e,
        Ok(schema) => build(text.as_bytes(), &schema, &mut |_| {}, &mut |_| {}).unwrap_err(),
    }
}

#[test]
fn a_csv_becomes_two_tables_that_answer_with_the_row_fields() {
    let (schema, i4, r4, i6, r6) = load(FILE);
    assert_eq!(
        schema.columns(),
        ["country_iso_code", "city_name", "location"]
    );
    let a = 0x0100_0000u128 + 7;
    let got = find(&i4, &r4, a).expect("1.0.0.7");
    assert_eq!(
        schema.decode(&got).unwrap(),
        [
            ("country_iso_code", "AU"),
            ("city_name", "Brisbane"),
            ("location", "-27.47,153.02")
        ]
    );
    let got = find(&i4, &r4, 0x0100_0100 + 255).expect("1.0.1.255");
    assert_eq!(
        schema.decode(&got).unwrap()[1],
        ("city_name", "Fuzhou, Fujian")
    );
    assert_eq!(find(&i4, &r4, 0x0100_0200), None);
    // An empty value is left out of the answer; a doubled quote is one quote.
    let got = find(&i6, &r6, 0x2001_0200u128 << 96).expect("tokyo");
    assert_eq!(
        schema.decode(&got).unwrap(),
        [("country_iso_code", "JP"), ("city_name", "Tokyo \"Edo\"")]
    );
    assert!(find(&i6, &r6, (0x2001_0300u128 << 96) + 5).is_some());
    assert_eq!(find(&i6, &r6, 1), None);
    let loaded = build(FILE.as_bytes(), &schema, &mut |_| {}, &mut |_| {}).unwrap();
    assert_eq!((loaded.v4_ranges, loaded.v6_ranges), (2, 2));
}

#[test]
fn a_quoted_field_may_hold_a_line_break_and_a_bom_and_crlf_are_read() {
    let text = "\u{feff}network,name\r\n10.0.0.0/8,\"two\nlines\"\r\n";
    let (schema, i4, r4, ..) = load(text);
    let got = find(&i4, &r4, 0x0A00_0001).unwrap();
    assert_eq!(schema.decode(&got).unwrap(), [("name", "two\nlines")]);
}

#[test]
fn a_bad_file_is_refused_at_its_row_with_its_reason() {
    let cases: [(&str, u64, &str); 12] = [
        ("", 1, "the file is empty"),
        ("a,b\n", 1, "the first column must be [cidr] or [network]"),
        ("cidr\n", 1, "the file names no field after the cidr"),
        ("cidr,a\n1.0.0.0/24\n", 2, "1 columns, the header has 2"),
        ("cidr,a\n1.0.0.0/24,x,y\n", 2, "3 columns, the header has 2"),
        (
            "cidr,a\n1.0.0.0,x\n",
            2,
            "[1.0.0.0] is not an address and a prefix length",
        ),
        (
            "cidr,a\n1.0.0.0/x,x\n",
            2,
            "[1.0.0.0/x] has a prefix length that is not a number",
        ),
        (
            "cidr,a\nhost/24,x\n",
            2,
            "[host/24] does not start with an address",
        ),
        (
            "cidr,a\n1.0.0.0/33,x\n",
            2,
            "[1.0.0.0/33] has a prefix longer than 32 bits",
        ),
        (
            "cidr,a\n1.0.0.1/24,x\n",
            2,
            "[1.0.0.1/24] has bits set after its prefix",
        ),
        (
            "cidr,a\n1.0.1.0/24,x\n1.0.0.0/24,y\n",
            3,
            "bad range: a range starts at or before the end of the one before",
        ),
        (
            "cidr,a\n1.0.0.0/23,x\n1.0.1.0/24,y\n",
            3,
            "bad range: a range starts at or before the end of the one before",
        ),
    ];
    for (text, row, reason) in cases {
        let e = err(text);
        assert_eq!((e.row, e.reason.as_str()), (row, reason), "{text:?}");
        assert_eq!(e.to_string(), format!("row {row}: {reason}"));
    }
}

#[test]
fn a_value_over_255_bytes_and_a_quote_left_open_are_refused() {
    let long = "x".repeat(256);
    let e = err(&format!("cidr,a\n1.0.0.0/24,{long}\n"));
    assert_eq!(e.row, 2);
    assert!(e.reason.contains("256 bytes, over 255"), "{}", e.reason);
    let ok = "x".repeat(255);
    assert!(scan(format!("cidr,a\n1.0.0.0/24,{ok}\n").as_bytes()).is_ok());
    let e = err("cidr,a\n1.0.0.0/24,\"open\n");
    assert_eq!(
        (e.row, e.reason.as_str()),
        (2, "a quoted field is not closed")
    );
    let big = "y".repeat(70_000);
    let e = err(&format!("cidr,a\n1.0.0.0/24,\"{big}\"\n"));
    assert_eq!((e.row, e.reason.as_str()), (2, "a record is over 64 KiB"));
}

#[test]
fn a_payload_over_4_kib_is_refused_and_a_changed_header_is_not_built() {
    let header: Vec<String> = (0..20).map(|i| format!("c{i}")).collect();
    let value = "v".repeat(250);
    let row = vec![value; 20].join(",");
    let e = err(&format!("cidr,{}\n1.0.0.0/24,{row}\n", header.join(",")));
    assert!(e.reason.contains("over 4096 bytes"), "{}", e.reason);
    let schema = scan("cidr,a\n1.0.0.0/24,x\n".as_bytes()).unwrap();
    let e = build(
        "cidr,b\n1.0.0.0/24,x\n".as_bytes(),
        &schema,
        &mut |_| {},
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(
        (e.row, e.reason.as_str()),
        (1, "the header is not the one that was scanned")
    );
}

#[test]
fn a_value_wider_than_the_scan_made_room_for_is_refused_and_a_payload_decodes_only_whole() {
    let schema = scan("cidr,a\n1.0.0.0/24,xx\n".as_bytes()).unwrap();
    let e = build(
        "cidr,a\n1.0.0.0/24,xxx\n".as_bytes(),
        &schema,
        &mut |_| {},
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(e.row, 2);
    assert!(e.reason.contains("wider than its room"), "{}", e.reason);
    assert_eq!(
        schema.decode(&[1, b'x']).unwrap_err().to_string(),
        "corrupt table: a payload is not the schema's width"
    );
    assert_eq!(
        schema.decode(&[2, 0xff, 0xfe]).unwrap_err().to_string(),
        "corrupt table: a value is not UTF-8"
    );
    assert_eq!(
        schema.decode(&[3, b'x', b'y']).unwrap_err().to_string(),
        "corrupt table: a value is longer than its room"
    );
}
