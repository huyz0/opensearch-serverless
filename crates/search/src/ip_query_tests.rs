//! Tests of the `ip` field's queries; compiled only under `#[cfg(test)]`.

use lucene_search::Clause;
use lucene_search::extended_query::ExtendedQuery;

use super::{range, step, term, terms};
use crate::dsl::Value;

fn text(s: &str) -> Value {
    Value::Str(s.into())
}

fn corners(c: &Clause) -> (Vec<u8>, Vec<u8>) {
    match c {
        Clause::Extended(e) => match &**e {
            ExtendedQuery::PointRange(q) => {
                assert_eq!((q.num_dims, q.bytes_per_dim), (1, 16));
                (q.lower.clone(), q.upper.clone())
            }
            other => panic!("built {other:?}"),
        },
        other => panic!("built {other:?}"),
    }
}

fn v4(a: [u8; 4]) -> Vec<u8> {
    let mut out = vec![0; 10];
    out.extend([0xff, 0xff]);
    out.extend(a);
    out
}

#[test]
fn a_cidr_block_counts_an_ipv4_prefix_on_its_four_bytes() {
    let q = term("ip", &text("192.168.7.9/16")).expect("builds");
    assert_eq!(
        corners(&q),
        (v4([192, 168, 0, 0]), v4([192, 168, 255, 255]))
    );
    let q = term("ip", &text("10.1.2.3/32")).expect("builds");
    assert_eq!(corners(&q), (v4([10, 1, 2, 3]), v4([10, 1, 2, 3])));
    let q = term("ip", &text("2001:db8::/33")).expect("builds");
    let (lower, upper) = corners(&q);
    assert_eq!(&lower[..5], &[0x20, 0x01, 0x0d, 0xb8, 0x00]);
    assert_eq!(&upper[..5], &[0x20, 0x01, 0x0d, 0xb8, 0x7f]);
    assert!(lower[5..].iter().all(|&b| b == 0));
    assert!(upper[5..].iter().all(|&b| b == 0xff));
    // A trailing slash is dropped as `String.split` drops it, leaving no prefix.
    let e = term("ip", &text("10.0.0.0/")).expect_err("refused");
    assert_eq!(e.reason, "Expected [ip/prefix] but was [10.0.0.0/]");
    let e = term("ip", &text("10.0.0.0/-1")).expect_err("refused");
    assert!(
        e.reason.starts_with("Illegal prefix length [-1]"),
        "{}",
        e.reason
    );
    let e = term("ip", &text("::/129")).expect_err("refused");
    assert!(
        e.reason.starts_with("Illegal prefix length [129]"),
        "{}",
        e.reason
    );
    let e = term("ip", &text("10.0.0.0/99999999999")).expect_err("refused");
    assert_eq!(e.kind, "number_format_exception");
}

#[test]
fn an_excluded_bound_steps_to_the_next_address_and_carries() {
    let mut b = [0u8; 16];
    b[15] = 0xff;
    let mut want = [0u8; 16];
    want[14] = 1;
    assert_eq!(step(b, true), want);
    assert_eq!(step(want, false), b);
    let q = range(
        "ip",
        Some(&text("10.0.0.255")),
        Some(&text("10.0.1.0")),
        false,
        false,
    )
    .expect("builds");
    assert_eq!(corners(&q), (v4([10, 0, 1, 0]), v4([10, 0, 0, 255])));
    let q = range("ip", None, None, true, true).expect("builds");
    assert_eq!(corners(&q), (vec![0; 16], vec![0xff; 16]));
    for (from, to, lower, upper) in [
        (
            Some("ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
            None,
            false,
            true,
        ),
        (None, Some("::"), true, false),
    ] {
        let q = range(
            "ip",
            from.map(text).as_ref(),
            to.map(text).as_ref(),
            lower,
            upper,
        )
        .expect("builds");
        assert!(matches!(q, Clause::MatchNoDocs(_)), "{q:?}");
    }
}

#[test]
fn terms_build_one_query_per_kind_and_a_union_of_both() {
    let one = terms("ip", &[text("10.0.0.1")]).expect("builds");
    assert_eq!(corners(&one), (v4([10, 0, 0, 1]), v4([10, 0, 0, 1])));
    let set = terms("ip", &[text("10.0.0.1"), text("::1"), text("10.0.0.1")]).expect("builds");
    match set {
        Clause::Extended(e) => match *e {
            ExtendedQuery::PointInSet(q) => assert_eq!(q.points.len(), 2),
            other => panic!("built {other:?}"),
        },
        other => panic!("built {other:?}"),
    }
    let mask = terms("ip", &[text("10.0.0.0/8")]).expect("builds");
    assert_eq!(corners(&mask), (v4([10, 0, 0, 0]), v4([10, 255, 255, 255])));
    for values in [
        vec![text("10.0.0.0/8"), text("11.0.0.0/8")],
        vec![text("10.0.0.1"), text("11.0.0.0/8")],
    ] {
        let q = terms("ip", &values).expect("builds");
        assert!(matches!(q, Clause::ConstantScore(_)), "{q:?}");
    }
    assert!(matches!(
        terms("ip", &[]).expect("builds"),
        Clause::MatchNoDocs(_)
    ));
}
