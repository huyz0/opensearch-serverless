//! IP text parsed and written as `InetAddresses` and `InetAddressPoint` do.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::{format, parse};

fn round(text: &str) -> Option<String> {
    parse(text).map(|b| format(&b))
}

#[test]
fn ipv4_is_mapped_into_ipv6() {
    let b = parse("192.168.1.10").expect("parses");
    assert_eq!(&b[..12], &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff]);
    assert_eq!(&b[12..], &[192, 168, 1, 10]);
    assert_eq!(format(&b), "192.168.1.10");
    // A mapped IPv6 text is the IPv4 address.
    assert_eq!(round("::ffff:10.0.0.1").as_deref(), Some("10.0.0.1"));
    assert_eq!(round("::FFFF:a00:1").as_deref(), Some("10.0.0.1"));
}

#[test]
fn ipv6_is_written_with_its_longest_zero_run_compressed() {
    for (text, written) in [
        ("2001:db8:0:0:0:0:2:1", "2001:db8::2:1"),
        ("2001:DB8::1", "2001:db8::1"),
        ("::", "::"),
        ("::1", "::1"),
        ("1::", "1::"),
        ("1:0:0:2:0:0:0:3", "1:0:0:2::3"),
        ("1:0:2:3:4:5:6:7", "1:0:2:3:4:5:6:7"),
        ("0:0:1:0:0:2:3:4", "::1:0:0:2:3:4"),
        ("::192.168.0.1", "::c0a8:1"),
        ("fe80::1%eth0", "fe80::1"),
        ("0001:0002:0003:0004:0005:0006:0007:0008", "1:2:3:4:5:6:7:8"),
    ] {
        assert_eq!(round(text).as_deref(), Some(written), "{text}");
    }
}

#[test]
fn text_that_is_not_an_ip_literal_is_refused() {
    for text in [
        "",
        "1",
        "1.2.3",
        "1.2.3.4.5",
        "256.1.1.1",
        "01.2.3.4",
        "1.2.3.a",
        "1.2.3.-4",
        "host.example",
        ":::",
        "1::2::3",
        "1:2:3:4:5:6:7:8:9",
        "1:2:3:4:5:6:7",
        ":1:2:3:4:5:6:7",
        "1:2:3:4:5:6:7:",
        "1::2:3:4:5:6:7:8",
        "10000::",
        "1.2.3.4:5::",
        "::1%",
        "true",
        " 1.2.3.4",
    ] {
        assert_eq!(parse(text), None, "{text}");
    }
}
