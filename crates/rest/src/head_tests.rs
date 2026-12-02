//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;

const LIMITS: HeadLimits = HeadLimits {
    max_initial_line: 64,
    max_header_bytes: 64,
};

fn reason(e: &RestError) -> (&str, &str) {
    e.as_exception()
        .map(|x| (x.kind(), x.reason()))
        .unwrap_or_default()
}

fn parsed(raw: &[u8]) -> Head {
    let Ok(Scan::Complete(end)) = scan(raw, &LIMITS) else {
        panic!("complete head");
    };
    let mut h = Head::new(4);
    h.parse(raw, end).expect("parses");
    h
}

/// `cargo test -p oss-rest --release --lib head_bench -- --ignored --nocapture`
#[test]
#[ignore = "timing only"]
fn head_bench() {
    let raw = b"POST /logs-2026/_search?size=10&q=a%20b HTTP/1.1\r\nHost: search.example.com:9200\r\nUser-Agent: opensearch-py/2.4.2 (Python 3.12.1)\r\nAccept: application/json\r\nContent-Type: application/json\r\nAuthorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ0ZW5hbnQtMSJ9.abcdefghijklmnopqrstuvwxyz0123456789\r\nX-Opaque-Id: req-8f14e45f-ceea-467f-a0e6-12ab34cd56ef\r\nContent-Length: 128\r\nAccept-Encoding: identity\r\n\r\n";
    let limits = HeadLimits {
        max_initial_line: 4096,
        max_header_bytes: 16384,
    };
    let mut h = Head::new(100);
    let n = 500_000;
    let t = std::time::Instant::now();
    let mut sink = 0usize;
    for _ in 0..n {
        let raw = std::hint::black_box(&raw[..]);
        let Ok(Scan::Complete(end)) = scan(raw, &limits) else {
            panic!("complete");
        };
        h.parse(raw, end).expect("parses");
        sink += h.header_count();
    }
    println!(
        "ns/head={} ({} bytes) {sink}",
        t.elapsed().as_nanos() / n as u128,
        raw.len()
    );
}

#[test]
fn a_header_value_is_utf8_without_control_bytes_but_tab() {
    assert!(valid_value(b""));
    assert!(valid_value(b"plain text 123"));
    assert!(valid_value(b"a\tb"));
    assert!(valid_value("caf\u{e9} \u{1f600}".as_bytes()));
    assert!(!valid_value(b"a\x00b"));
    assert!(!valid_value(b"a\x1fb"));
    assert!(valid_value(b"a\x7fb"));
    assert!(!valid_value(b"bad \xc3\x28"));
    assert!(!valid_value(b"\xff"));
    // A control byte beside valid non-ASCII is still refused.
    assert!(!valid_value("caf\u{e9}\n".as_bytes()));
}

#[test]
fn a_head_parses_into_ranges() {
    let raw = b"\r\nPOST /i/_search?q=x HTTP/1.1\r\nHost: a\r\nContent-Type:  application/json \r\nX-A: 1\nx-a: 2\r\n\r\nbody";
    let h = parsed(raw);
    assert_eq!(&raw[h.method.clone()], b"POST");
    assert_eq!(&raw[h.target.clone()], b"/i/_search?q=x");
    assert_eq!(h.version, Version::Http11);
    assert_eq!(h.header(raw, "content-type"), Some("application/json"));
    assert_eq!(h.header(raw, "HOST"), Some("a"));
    assert_eq!(h.headers(raw, "x-a").collect::<Vec<_>>(), ["1", "2"]);
    assert_eq!(h.header(raw, "missing"), None);
    assert_eq!(h.header_count(), 4);
    assert_eq!(scan(raw, &LIMITS).ok(), Some(Scan::Complete(raw.len() - 4)));
}

#[test]
fn partial_heads_ask_for_more() {
    assert_eq!(scan(b"GET / HT", &LIMITS).ok(), Some(Scan::Partial));
    assert_eq!(
        scan(b"GET / HTTP/1.1\r\nHost: a\r\n", &LIMITS).ok(),
        Some(Scan::Partial)
    );
    assert_eq!(scan(b"", &LIMITS).ok(), Some(Scan::Partial));
    let h = parsed(b"GET / HTTP/1.0\n\n");
    assert_eq!(h.version, Version::Http10);
}

#[test]
fn the_initial_line_limit_holds_at_max_and_refuses_one_more() {
    let line = |n: usize| format!("GET /{} HTTP/1.1", "a".repeat(n - 14));
    let at = format!("{}\r\n\r\n", line(64));
    assert!(matches!(
        scan(at.as_bytes(), &LIMITS),
        Ok(Scan::Complete(_))
    ));
    let over = format!("{}\r\n\r\n", line(65));
    let e = scan(over.as_bytes(), &LIMITS).expect_err("one past");
    assert_eq!(
        reason(&e),
        (
            "too_long_http_line_exception",
            "An HTTP line is larger than 64 bytes."
        )
    );
    assert!(e.closes_connection());
    // Without its newline yet, a line already past the limit is refused.
    assert!(scan(line(65).as_bytes(), &LIMITS).is_err());
    assert!(scan(line(64).as_bytes(), &LIMITS).is_ok());
}

#[test]
fn the_header_limit_holds_at_max_and_refuses_one_more() {
    // Each header line counts with its line ending: 62 bytes plus CRLF.
    let at = format!("GET / HTTP/1.1\r\nA: {}\r\n\r\n", "b".repeat(59));
    assert!(matches!(
        scan(at.as_bytes(), &LIMITS),
        Ok(Scan::Complete(_))
    ));
    let over = format!("GET / HTTP/1.1\r\nA: {}\r\n\r\n", "b".repeat(60));
    let e = scan(over.as_bytes(), &LIMITS).expect_err("one past");
    assert_eq!(
        reason(&e),
        (
            "too_long_http_header_exception",
            "HTTP header is larger than 64 bytes."
        )
    );
    let partial = format!("GET / HTTP/1.1\r\nA: {}", "b".repeat(70));
    assert!(scan(partial.as_bytes(), &LIMITS).is_err());
}

#[test]
fn the_header_count_limit_holds_at_max_and_refuses_one_more() {
    let h = parsed(b"GET / HTTP/1.1\r\na:1\r\nb:2\r\nc:3\r\nd:4\r\n\r\n");
    assert_eq!(h.header_count(), 4);
    let raw = b"GET / HTTP/1.1\r\na:1\r\nb:2\r\nc:3\r\nd:4\r\ne:5\r\n\r\n";
    let Ok(Scan::Complete(end)) = scan(raw, &LIMITS) else {
        panic!("complete")
    };
    let e = Head::new(4).parse(raw, end).expect_err("one past");
    assert_eq!(
        reason(&e),
        (
            "too_long_http_header_exception",
            "HTTP request has more than 4 headers."
        )
    );
}

#[test]
fn malformed_heads_are_refused() {
    for raw in [
        &b"GET /\r\n\r\n"[..],
        b"GET / HTTP/1.1 x\r\n\r\n",
        b"G(T / HTTP/1.1\r\n\r\n",
        b" / HTTP/1.1\r\n\r\n",
        b"GET / HTTP/2\r\n\r\n",
        b"GET \xff HTTP/1.1\r\n\r\n",
        b"GET  HTTP/1.1\r\n\r\n",
        b"GET / HTTP/1.1\r\nnocolon\r\n\r\n",
        b"GET / HTTP/1.1\r\n: v\r\n\r\n",
        b"GET / HTTP/1.1\r\nb@d: v\r\n\r\n",
        b"GET / HTTP/1.1\r\na: v\r\n folded\r\n\r\n",
        b"GET / HTTP/1.1\r\na: \xff\r\n\r\n",
        b"GET / HTTP/1.1\r\na: x\x01y\r\n\r\n",
    ] {
        let Ok(Scan::Complete(end)) = scan(raw, &LIMITS) else {
            panic!("complete {raw:?}")
        };
        let e = Head::new(4).parse(raw, end).expect_err("malformed");
        assert_eq!(e.status(), 400, "{raw:?}");
        assert!(e.closes_connection());
    }
}

fn trusted(raw: &[u8], secret: Option<&str>) -> (Head, Option<String>) {
    let wide = HeadLimits {
        max_initial_line: 64,
        max_header_bytes: 512,
    };
    let Ok(Scan::Complete(end)) = scan(raw, &wide) else {
        panic!("complete head");
    };
    let mut h = Head::new(8);
    h.parse(raw, end).expect("parses");
    let secret = secret.map(crate::trusted::TrustedSecret::new);
    let got = h
        .take_trusted(raw, secret.as_ref())
        .map(|r| String::from_utf8(raw[r].to_vec()).unwrap());
    (h, got)
}

// docs/specs/security-complete AC-51
#[test]
fn the_subject_needs_one_of_each_header_and_the_secret() {
    let ok =
        b"GET / HTTP/1.1\r\nX-Oss-Client-Dn: alice\r\nx-oss-client-secret: s3\r\nHost: a\r\n\r\n";
    let (h, got) = trusted(ok, Some("s3"));
    assert_eq!(got.as_deref(), Some("alice"));
    assert_eq!(h.header_count(), 1, "both headers are gone");
    assert!(h.header(ok, "x-oss-client-dn").is_none());
    assert!(h.header(ok, "x-oss-client-secret").is_none());
    // Wrong secret, no secret configured, a missing half: no subject, headers gone.
    for (raw, secret) in [
        (&ok[..], Some("other")),
        (&ok[..], Some("s3x")),
        (&ok[..], None),
        (
            &b"GET / HTTP/1.1\r\nx-oss-client-dn: alice\r\nHost: a\r\n\r\n"[..],
            Some("s3"),
        ),
        (
            &b"GET / HTTP/1.1\r\nx-oss-client-secret: s3\r\nHost: a\r\n\r\n"[..],
            Some("s3"),
        ),
    ] {
        let (h, got) = trusted(raw, secret);
        assert_eq!(got, None, "{}", String::from_utf8_lossy(raw));
        assert_eq!(h.header_count(), 1);
    }
}

// docs/specs/security-complete AC-51
#[test]
fn duplicate_subject_or_secret_headers_give_no_subject() {
    for raw in [
        &b"GET / HTTP/1.1\r\nx-oss-client-dn: bob\r\nx-oss-client-dn: alice\r\nx-oss-client-secret: s3\r\nHost: a\r\n\r\n"[..],
        &b"GET / HTTP/1.1\r\nx-oss-client-dn: alice\r\nx-oss-client-secret: x\r\nx-oss-client-secret: s3\r\nHost: a\r\n\r\n"[..],
        &b"GET / HTTP/1.1\r\nx-oss-client-secret: s3\r\nx-oss-client-dn: alice\r\nX-OSS-CLIENT-DN: bob\r\nHost: a\r\n\r\n"[..],
    ] {
        let (h, got) = trusted(raw, Some("s3"));
        assert_eq!(got, None, "{}", String::from_utf8_lossy(raw));
        assert_eq!(h.header_count(), 1, "every copy is removed");
    }
}
