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
