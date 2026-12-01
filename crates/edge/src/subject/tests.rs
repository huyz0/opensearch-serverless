use super::*;
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair};

fn cert(subject: &[(DnType, &str)]) -> Vec<u8> {
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    let mut dn = DistinguishedName::new();
    for (kind, value) in subject {
        dn.push(kind.clone(), *value);
    }
    params.distinguished_name = dn;
    let key = KeyPair::generate().unwrap();
    // ALLOC: a test certificate.
    params.self_signed(&key).unwrap().der().to_vec()
}

// docs/specs/security-complete AC-53
#[test]
fn the_one_attribute_is_the_name() {
    let der = cert(&[
        (DnType::OrganizationName, "Acme"),
        (DnType::CommonName, "alice"),
    ]);
    assert_eq!(name_of(&der, "CN").as_deref(), Some("alice"));
    assert_eq!(name_of(&der, "O").as_deref(), Some("Acme"));
    assert_eq!(name_of(&der, "OU"), None, "absent");
    assert_eq!(name_of(&der, "SERIAL"), None, "unknown attribute");
    assert!(known("CN") && !known("cn"));
}

// docs/specs/security-complete AC-53
#[test]
fn an_unacceptable_subject_sends_no_name() {
    let two = cert(&[
        (DnType::CommonName, "a"),
        // ALLOC: a test attribute type.
        (DnType::CustomDnType(vec![2, 5, 4, 3]), "b"),
    ]);
    assert_eq!(name_of(&two, "CN"), None, "two CNs");
    for bad in [
        "",
        " bob",
        "bob ",
        "a,CN=admin",
        "a\u{1}b",
        "a\u{7f}",
        "a\nb",
        &"x".repeat(129),
    ] {
        let der = cert(&[(DnType::CommonName, bad)]);
        let got = name_of(&der, "CN");
        // A comma is a legal character in a name and is passed on whole.
        if bad == "a,CN=admin" {
            assert_eq!(got.as_deref(), Some(bad));
        } else {
            assert_eq!(got, None, "{bad:?}");
        }
    }
    let edge = cert(&[(DnType::CommonName, &"x".repeat(128))]);
    assert_eq!(name_of(&edge, "CN").map(|n| n.len()), Some(128));
    assert_eq!(name_of(b"not a certificate", "CN"), None);
}
