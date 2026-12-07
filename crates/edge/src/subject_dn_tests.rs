//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;

/// Every recorded case: (name, DER, Java's output, whether the edge prints the same).
fn cases() -> Vec<(String, Vec<u8>, String, bool)> {
    let text = include_str!("../../../fixtures/x500-names/names.tsv");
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
        rows.push((cols[0].to_owned(), bytes(cols[1]), java, cols[3] == "same"));
    }
    rows
}

// docs/specs/security-parity AC-36
#[test]
fn the_dn_is_printed_as_java_prints_it() {
    let rows = cases();
    assert!(rows.len() >= 40);
    for (case, der, java, same) in rows {
        let (_, name) = X509Name::from_der(&der).unwrap();
        let got = print(&name);
        if same {
            assert_eq!(got.as_deref(), Some(java.as_str()), "{case}");
        } else {
            assert_eq!(got, None, "{case}: java printed {java:?}");
        }
    }
}

// docs/specs/security-parity AC-36
#[test]
fn a_certificate_gives_its_subject_dn() {
    use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair};
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::OrganizationName, "Acme");
    dn.push(DnType::CommonName, "a,CN=admin");
    params.distinguished_name = dn;
    let key = KeyPair::generate().unwrap();
    let der = params.self_signed(&key).unwrap().der().to_vec();
    assert_eq!(dn_of(&der).as_deref(), Some("CN=a\\,CN\\=admin,O=Acme"));
    assert_eq!(dn_of(b"not a certificate"), None);
}

// docs/specs/security-parity AC-36
#[test]
fn escaping_marks_only_the_edges_and_the_specials() {
    let esc = |v: &str| {
        let mut out = String::new();
        escape(v, &mut out);
        out
    };
    assert_eq!(esc(" a b "), "\\ a b\\ ");
    assert_eq!(esc("  "), "\\ \\ ");
    assert_eq!(esc("a\0b"), "a\\00b");
    assert_eq!(esc("x=y#z"), "x\\=y\\#z");
    assert_eq!(esc(""), "");
}

// docs/specs/security-parity AC-36
#[test]
fn identifiers_carry_class_constructed_bit_and_tag() {
    use x509_parser::der_parser::asn1_rs::{Class, Header, Length, Tag};
    let id = |class, constructed, tag| {
        identifier(&Header::new(
            class,
            constructed,
            Tag(tag),
            Length::Definite(0),
        ))
    };
    assert_eq!(id(Class::Universal, false, 12), Some(0x0c));
    assert_eq!(id(Class::Universal, true, 16), Some(0x30));
    assert_eq!(id(Class::ContextSpecific, false, 0), Some(0x80));
    assert_eq!(id(Class::Application, true, 1), Some(0x61));
    assert_eq!(id(Class::Private, false, 30), Some(0xde));
    assert_eq!(id(Class::Universal, false, 31), None, "a long-form tag");
}

// docs/specs/security-parity AC-36
#[test]
fn hex_values_carry_their_length_form() {
    let hexed = |len: usize| {
        let mut out = String::new();
        hex(4, &vec![0xab; len], &mut out).map(|()| out)
    };
    assert_eq!(hexed(1).as_deref(), Some("#0401ab"));
    assert!(hexed(127).unwrap().starts_with("#047f"));
    assert!(hexed(128).unwrap().starts_with("#048180"));
    assert!(hexed(255).unwrap().starts_with("#0481ff"));
    assert!(hexed(256).unwrap().starts_with("#04820100"));
    assert!(hexed(MAX_DN_BYTES).is_some());
    assert_eq!(hexed(MAX_DN_BYTES + 1), None);
}
