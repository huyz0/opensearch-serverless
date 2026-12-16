#![allow(missing_docs)]
//! The JDK's `javax.xml.crypto.dsig` as the oracle (fixtures/README.md): exclusive canonical
//! bytes of each recorded case, and signed SAML responses that verify.

use std::path::{Path, PathBuf};

use oss_xmldsig::{DSIG_NS, Document, Limits, PublicKey, exclusive, verify_enveloped};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

// The fixtures are small files of this crate, read whole by the test only.
#[allow(clippy::disallowed_methods)]
fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn by_id(doc: &Document, id: &str) -> usize {
    doc.elements()
        .find(|e| doc.attr(*e, "ID") == Some(id))
        .expect("id")
}

#[test]
fn every_case_canonicalises_to_the_jdks_bytes() {
    let mut seen = 0;
    let mut cases: Vec<PathBuf> = std::fs::read_dir(fixtures().join("cases"))
        .expect("cases")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "xml"))
        .collect();
    cases.sort();
    for case in cases {
        let doc = Document::parse(&read(&case), Limits::default()).expect("parses");
        let target = by_id(&doc, "target");
        let inclusive: &[Option<&str>] = if case.to_string_lossy().contains("incl") {
            &[Some("xs"), None]
        } else {
            &[]
        };
        let mut out = Vec::new();
        exclusive(&doc, target, None, inclusive, &mut out).expect("c14n");
        let want = read(&case.with_extension("c14n"));
        assert_eq!(
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(&want),
            "{}",
            case.display()
        );
        seen += 1;
    }
    assert_eq!(seen, 8, "every recorded case is checked");
}

fn key(alias: &str) -> PublicKey {
    PublicKey::from_certificate(&read(&fixtures().join(format!("{alias}.der")))).expect("key")
}

fn signatures(doc: &Document) -> Vec<usize> {
    doc.elements()
        .filter(|e| doc.is(*e, DSIG_NS, "Signature"))
        .collect()
}

#[test]
fn every_signed_response_verifies_with_its_key_only() {
    for alias in ["rsa", "ec"] {
        let other = if alias == "rsa" { "ec" } else { "rsa" };
        for what in ["assertion", "response", "both"] {
            let file = fixtures().join(format!("saml/{alias}-{what}.xml"));
            let doc = Document::parse(&read(&file), Limits::default()).expect("parses");
            let sigs = signatures(&doc);
            assert_eq!(
                sigs.len(),
                if what == "both" { 2 } else { 1 },
                "{}",
                file.display()
            );
            for s in sigs {
                let signed =
                    verify_enveloped(&doc, s, &[key(other), key(alias)]).expect("verifies");
                assert!(doc.attr(signed, "ID").is_some());
                assert!(
                    verify_enveloped(&doc, s, &[key(other)]).is_err(),
                    "the other key"
                );
            }
        }
    }
}

#[test]
fn signed_info_canonicalises_to_the_jdks_bytes() {
    for alias in ["rsa", "ec"] {
        for what in ["assertion", "both"] {
            let file = fixtures().join(format!("saml/{alias}-{what}.xml"));
            let doc = Document::parse(&read(&file), Limits::default()).expect("parses");
            let assertion = by_id(&doc, "_assert1");
            let sig = doc
                .child_elements(assertion)
                .find(|e| doc.is(*e, DSIG_NS, "Signature"))
                .expect("sig");
            let info = doc.child_elements(sig).next().expect("SignedInfo");
            let mut out = Vec::new();
            exclusive(&doc, info, None, &[], &mut out).expect("c14n");
            let want = read(&fixtures().join(format!("saml/{alias}-{what}.assertion.signedinfo")));
            assert_eq!(
                String::from_utf8_lossy(&out),
                String::from_utf8_lossy(&want)
            );
        }
    }
}
