//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;

// docs/specs/security-parity AC-61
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

// docs/specs/security-parity AC-61
#[test]
fn dates_and_addresses_are_javas_forms() {
    assert_eq!(instant(0), "1970-01-01T00:00:00Z");
    assert_eq!(instant(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(instant(1_796_659_581), "2026-12-07T16:06:21Z");
    assert_eq!(instant(-1), "1969-12-31T23:59:59Z");
    assert_eq!(instant(253_402_300_799), "9999-12-31T23:59:59Z");
    assert_eq!(instant(-11_670_998_400), "1600-02-29T00:00:00Z");
    assert_eq!(instant(-8_515_238_400), "1700-03-01T00:00:00Z");
    assert_eq!(instant(-2_203_977_600), "1900-02-28T00:00:00Z");
    assert_eq!(instant(-2_203_891_200), "1900-03-01T00:00:00Z");
    assert_eq!(instant(4_107_456_000), "2100-02-28T00:00:00Z");
    assert_eq!(instant(4_107_542_400), "2100-03-01T00:00:00Z");
    assert_eq!(instant(13_569_379_200), "2399-12-31T00:00:00Z");
    assert_eq!(instant(13_574_563_200), "2400-02-29T00:00:00Z");
    assert_eq!(instant(13_574_649_600), "2400-03-01T00:00:00Z");
    assert_eq!(instant(-62_135_596_800), "0001-01-01T00:00:00Z");
    assert_eq!(ip(&[10, 0, 0, 1]).as_deref(), Some("10.0.0.1"));
    let mut v6 = [0u8; 16];
    v6[15] = 1;
    assert_eq!(ip(&v6).as_deref(), Some("0:0:0:0:0:0:0:1"));
    assert_eq!(ip(&[1, 2, 3]), None);
}

// docs/specs/security-parity AC-61
#[test]
fn the_loaded_files_list_the_client_ca_first_then_the_key_material() {
    let dir = std::env::temp_dir().join(format!("oss-cert-info-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let pem = include_str!("../../../fixtures/x500-names/cert-info/c.pem");
    let cert = dir.join("cert.pem");
    let ca = dir.join("ca.pem");
    std::fs::write(&cert, pem).expect("cert");
    std::fs::write(&ca, format!("{pem}{pem}")).expect("ca");
    let listed = of_files(&cert, Some(&ca)).expect("loads");
    let keys: Vec<bool> = listed.iter().map(|c| c.has_private_key).collect();
    assert_eq!(keys, [false, false, true]);
    assert_eq!(of_files(&cert, None).expect("loads").len(), 1);
    std::fs::write(
        &cert,
        "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
    )
    .expect("bad");
    assert!(
        of_files(&cert, None).is_err(),
        "a certificate that does not parse"
    );
    assert!(of_files(&dir.join("missing.pem"), None).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}
