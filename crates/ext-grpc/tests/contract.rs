//! docs/specs/plugin-contract: the published contract under `docs/plugin/` is
//! held to the code that serves it.

// ARITH: indexes into a hex line the test wrote, bounded by its length.
#![allow(clippy::disallowed_methods, clippy::arithmetic_side_effects)]

use std::path::PathBuf;

use oss_ext::lifecycle::Event;
use oss_ext::rest::{Method, RestRequest, RestResponse};
use oss_ext::{POINTS, Status, Tier};
use oss_ext_grpc::wire::{
    CALL_PATH, DESCRIBE_PATH, encode_call, encode_call_response, parse_call_request,
    parse_call_response,
};

fn docs() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/plugin")
}

fn read(name: &str) -> String {
    std::fs::read_to_string(docs().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    let t = text.trim();
    (0..t.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&t[i..i + 2], 16).expect("hex"))
        .collect()
}

/// The vector `name` against `bytes`: equal, or written when
/// `OSS_BLESS_VECTORS` is set.
fn vector(name: &str, bytes: &[u8]) -> Vec<u8> {
    let path = format!("vectors/{name}.hex");
    if std::env::var_os("OSS_BLESS_VECTORS").is_some() {
        std::fs::write(docs().join(&path), format!("{}\n", hex(bytes))).expect("write");
    }
    let file = unhex(&read(&path));
    assert_eq!(hex(&file), hex(bytes), "{path} differs from the codec");
    file
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_owned(), b.to_owned())
}

// AC-1
#[test]
fn every_golden_vector_is_what_the_codec_writes_and_reads() {
    let request = RestRequest {
        method: Method::Get,
        tenant: "t1".into(),
        action: "geo.lookup".into(),
        path_params: vec![pair("id", "7")],
        query: vec![pair("q", "a")],
        headers: vec![pair("accept", "application/json")],
        body: b"{}".to_vec(),
    };
    let bytes = vector("rest_request", &request.encode());
    assert_eq!(RestRequest::decode(&bytes, 1024), Ok(request));

    let response = RestResponse {
        status: 200,
        headers: vec![pair("content-type", "application/json")],
        body: br#"{"ok":true}"#.to_vec(),
    };
    let bytes = vector("rest_response", &response.encode());
    assert_eq!(RestResponse::decode(&bytes, 1024), Ok(response));

    let plain = Event {
        kind: "index.created".into(),
        tenant: "t1".into(),
        index: "logs".into(),
        at_ms: 1_700_000_000_000,
        data: String::new(),
    };
    let bytes = vector("lifecycle_v1", &plain.encode());
    assert_eq!(bytes.first(), Some(&1));
    assert_eq!(Event::decode(&bytes), Ok(plain));

    let with_data = Event {
        kind: "settings.changed".into(),
        tenant: String::new(),
        index: String::new(),
        at_ms: 1_700_000_000_000,
        data: r#"{"plugins.geo.size":"5"}"#.into(),
    };
    let bytes = vector("lifecycle_v2", &with_data.encode());
    assert_eq!(bytes.first(), Some(&2));
    assert_eq!(Event::decode(&bytes), Ok(with_data));

    let call = vector("call_request", &encode_call("rest", b"\x01\x02", 4096));
    let parsed = parse_call_request(&call, 16).expect("a request");
    assert_eq!(
        (parsed.point, parsed.input, parsed.max_out),
        ("rest", &b"\x01\x02"[..], 4096)
    );

    let answer = vector("call_response", &encode_call_response(0, b"out", b"note"));
    let parsed = parse_call_response(&answer, 16).expect("a response");
    assert_eq!(
        (parsed.status, parsed.output, parsed.detail),
        (0, &b"out"[..], &b"note"[..])
    );
}

// AC-2
#[test]
fn the_proto_names_the_service_and_the_fields_the_wire_reads() {
    let proto = read("plugin.proto");
    let package = proto
        .lines()
        .find_map(|l| l.trim().strip_prefix("package "))
        .and_then(|l| l.strip_suffix(';'))
        .expect("a package");
    for (rpc, path) in [("Describe", DESCRIBE_PATH), ("Call", CALL_PATH)] {
        assert_eq!(path, format!("/{package}.Plugin/{rpc}"));
        assert!(
            proto.contains(&format!("rpc {rpc}(")),
            "the service has rpc {rpc}"
        );
    }
    for field in [
        "bytes manifest = 1;",
        "string point = 1;",
        "bytes input = 2;",
        "uint32 max_out = 3;",
        "uint32 status = 1;",
        "bytes output = 2;",
        "bytes detail = 3;",
    ] {
        assert!(proto.contains(field), "plugin.proto lacks `{field}`");
    }
}

fn table_rows(text: &str, heading: &str) -> Vec<Vec<String>> {
    text.lines()
        .skip_while(|l| l.trim() != heading)
        .skip(1)
        .skip_while(|l| !l.starts_with('|'))
        .take_while(|l| l.starts_with('|'))
        .skip(2)
        .map(|l| {
            l.trim_matches('|')
                .split('|')
                .map(|c| c.trim().trim_matches('`').to_owned())
                .collect()
        })
        .collect()
}

// AC-3
#[test]
fn the_point_and_status_tables_are_the_catalogue_and_the_status_codes() {
    let doc = read("contract.md");
    let rows = table_rows(&doc, "## Points");
    let mut names: Vec<_> = rows.iter().map(|r| r[0].clone()).collect();
    names.sort();
    let mut want: Vec<_> = POINTS.iter().map(|p| p.name.to_owned()).collect();
    want.sort();
    assert_eq!(names, want, "a row for every point and no other");
    for p in POINTS {
        let row = rows.iter().find(|r| r[0] == p.name).expect("row");
        let tiers: Vec<_> = p
            .tiers
            .iter()
            .map(|t| match t {
                Tier::Native => "native",
                Tier::Wasm => "wasm",
                Tier::Grpc => "grpc",
            })
            .collect();
        assert_eq!(row[1], p.version.to_string(), "{} version", p.name);
        assert_eq!(row[2], tiers.join(", "), "{} tiers", p.name);
        assert_eq!(row[3], p.max_in.to_string(), "{} max_in", p.name);
        assert_eq!(row[4], p.max_out.to_string(), "{} max_out", p.name);
        assert_eq!(row[5], p.activation().name(), "{} activation", p.name);
    }
    let codes = table_rows(&doc, "## Status codes");
    let all = [
        (0, Status::Ok),
        (-1, Status::BufferTooSmall),
        (-2, Status::InvalidArgument),
        (-3, Status::Unsupported),
        (-4, Status::Limit),
        (-5, Status::Cancelled),
        (-6, Status::Module),
        (-7, Status::NotInitialized),
    ];
    assert_eq!(codes.len(), all.len());
    for (code, status) in all {
        assert_eq!(oss_ext::status_of(code), Ok(status));
        assert!(
            codes.iter().any(|r| r[0] == code.to_string()),
            "status {code} has a row"
        );
    }
}
