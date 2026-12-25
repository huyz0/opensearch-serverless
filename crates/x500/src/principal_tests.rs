//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;

/// Every recorded case: (name, DER, what the plugin printed).
fn cases() -> Vec<(String, Vec<u8>, String)> {
    let text = include_str!("../../../fixtures/x500-names/principal.tsv");
    // ALLOC: the test's fixture rows.
    let mut rows = Vec::new();
    for line in text
        .split('\n')
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let cols: Vec<&str> = line.split('\t').collect();
        let bytes = |h: &str| -> Vec<u8> {
            (0..h.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&h[i..i.saturating_add(2)], 16).unwrap())
                .collect()
        };
        let java = String::from_utf8(bytes(cols[2])).unwrap();
        rows.push((cols[0].to_owned(), bytes(cols[1]), java));
    }
    rows
}

// docs/specs/stock-transport-tls AC-3
#[test]
fn the_principal_is_printed_as_the_security_plugin_prints_it() {
    let rows = cases();
    assert!(rows.len() >= 60);
    for (case, der, java) in rows {
        let (_, name) = X509Name::from_der(&der).unwrap();
        let got = print(&name);
        if java.contains('\u{fffd}') {
            assert_eq!(
                got, None,
                "{case}: Java replaced bytes that do not decode: no node"
            );
        } else {
            assert_eq!(got.as_deref(), Some(java.as_str()), "{case}");
        }
    }
}

// docs/specs/stock-transport-tls AC-3
#[test]
fn a_certificate_gives_its_principal() {
    use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair};
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::OrganizationName, "Acme, Inc.");
    dn.push(DnType::CommonName, "node-1");
    params.distinguished_name = dn;
    let key = KeyPair::generate().unwrap();
    let der = params.self_signed(&key).unwrap().der().to_vec();
    assert_eq!(
        of_certificate(&der).as_deref(),
        Some("CN=node-1,O=Acme\\, Inc.")
    );
    assert_eq!(of_certificate(b"not a certificate"), None);
}

// docs/specs/stock-transport-tls AC-3
#[test]
fn java_drops_one_trailing_space_of_a_quoted_value() {
    assert_eq!(reparsed("a ").as_deref(), Some("a"));
    assert_eq!(reparsed("a  ").as_deref(), Some("a "));
    assert_eq!(reparsed("\"a \"").as_deref(), Some("a"));
    assert_eq!(reparsed("\ra\r").as_deref(), Some("a"));
    assert_eq!(reparsed("\"\""), None);
}

// docs/specs/stock-transport-tls AC-3
#[test]
fn a_long_principal_is_none() {
    let name = |n: usize| {
        let cn = "x".repeat(n);
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        let mut dn = rcgen::DistinguishedName::new();
        dn.push(rcgen::DnType::CommonName, cn.as_str());
        params.distinguished_name = dn;
        let key = rcgen::KeyPair::generate().unwrap();
        of_certificate(params.self_signed(&key).unwrap().der())
    };
    assert_eq!(
        name(MAX_PRINCIPAL_BYTES - 3).map(|p| p.len()),
        Some(MAX_PRINCIPAL_BYTES)
    );
    assert_eq!(name(MAX_PRINCIPAL_BYTES - 2), None);
}

// docs/specs/stock-transport-tls AC-3
#[test]
fn a_value_is_quoted_for_an_edge_space_a_special_or_two_spaces_and_trimmed_otherwise() {
    let r = |v: &str| reparsed(v);
    // A trailing space quotes it: the quote keeps the CR before it.
    assert_eq!(r("a\r ").as_deref(), Some("a\r"));
    // A comma quotes it: one CR of the two is dropped, as the parser drops one.
    assert_eq!(r("a,b\r\r").as_deref(), Some("a,b\r"));
    // One space between words quotes nothing: unquoted, the CRs are trimmed.
    assert_eq!(r("a b\r\r").as_deref(), Some("a b"));
    assert_eq!(r("a  b\r\r").as_deref(), Some("a  b\r"));
}

// docs/specs/stock-transport-tls AC-3
#[test]
fn a_hex_value_carries_its_der_length_in_the_short_or_long_form() {
    let head = |n: usize| hex(0x0c, &vec![0xab; n]).map(|h| h[..h.len() - 2 * n].to_owned());
    assert_eq!(hex(0x04, &[]).as_deref(), Some("#0400"));
    assert_eq!(head(127).as_deref(), Some("#0c7f"));
    assert_eq!(head(128).as_deref(), Some("#0c8180"));
    assert_eq!(head(255).as_deref(), Some("#0c81ff"));
    assert_eq!(head(256).as_deref(), Some("#0c820100"));
    assert_eq!(head(MAX_PRINCIPAL_BYTES).as_deref(), Some("#0c821000"));
    assert_eq!(hex(0x0c, &vec![0; MAX_PRINCIPAL_BYTES + 1]), None);
    assert!(hex(0x04, &[0x01, 0xfe]).unwrap().ends_with("01fe"));
}
