//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;

// docs/specs/security-parity AC-45
#[test]
fn each_field_is_printed_as_java_prints_it() {
    let pem = include_bytes!("../../../fixtures/x500-names/cert-info/c.pem");
    let der = CertificateDer::from_pem_slice(pem).expect("pem");
    let info = describe(&der, true).expect("parses");
    let expected = include_str!("../../../fixtures/x500-names/cert-info/expected.tsv");
    let field = |name: &str| {
        expected
            .lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix('\t'))
            .expect("recorded")
            .to_owned()
    };
    assert_eq!(
        info.subject_dn.as_deref(),
        Some(field("subject_dn").as_str())
    );
    assert_eq!(info.issuer_dn.as_deref(), Some(field("issuer_dn").as_str()));
    assert_eq!(info.san, field("san"));
    assert_eq!(info.serial_number, field("serial_number"));
    assert_eq!(info.not_before, field("not_before"));
    assert_eq!(info.not_after, field("not_after"));
    assert!(info.has_private_key);
    assert_eq!(describe(b"not a certificate", false), None);
}

// docs/specs/security-parity AC-45
#[test]
fn dates_and_addresses_are_javas_forms() {
    assert_eq!(instant(0), "1970-01-01T00:00:00Z");
    assert_eq!(instant(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(instant(1_796_659_581), "2026-12-07T16:06:21Z");
    assert_eq!(instant(-1), "1969-12-31T23:59:59Z");
    assert_eq!(instant(253_402_300_799), "9999-12-31T23:59:59Z");
    assert_eq!(ip(&[10, 0, 0, 1]).as_deref(), Some("10.0.0.1"));
    let mut v6 = [0u8; 16];
    v6[15] = 1;
    assert_eq!(ip(&v6).as_deref(), Some("0:0:0:0:0:0:0:1"));
    assert_eq!(ip(&[1, 2, 3]), None);
}
