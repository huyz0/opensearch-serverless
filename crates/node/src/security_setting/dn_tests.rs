//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;

/// Java's output for every recorded name the edge sends as it is.
fn printed_by_java() -> Vec<String> {
    let text = include_str!("../../../../fixtures/x500-names/names.tsv");
    text.split('\n')
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let cols: Vec<&str> = l.split('\t').collect();
            (cols[3] == "same").then(|| {
                let h = cols[2];
                let bytes: Vec<u8> = (0..h.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&h[i..i.saturating_add(2)], 16).expect("hex"))
                    .collect();
                String::from_utf8(bytes).expect("utf-8")
            })
        })
        .collect()
}

// docs/specs/security-parity AC-38
#[test]
fn every_dn_java_prints_is_accepted_as_printed() {
    let names = printed_by_java();
    assert!(names.len() >= 30);
    for dn in names {
        // An empty value prints as `CN=`; it is a DN as printed too.
        assert!(is_printed(&dn), "{dn:?}");
    }
}

// docs/specs/security-parity AC-38
#[test]
fn a_dn_not_as_the_edge_prints_it_is_refused() {
    for bad in [
        "",
        "nginx",
        "CN=nginx, O=acme",
        "cn=nginx",
        "CN=a=b",
        "CN=a#b",
        "CN= lead",
        "CN=trail ",
        "CN=#0C0178",
        "CN=#0c017",
        "CN=#0c",
        "2.5.4.3=#0c0178",
        "2.5.04.97=#0c0178",
        "2=#0c0178",
        "X=#0c0178",
        "CN=a\\qb",
        "CN=a\\01",
        "CN=a\\",
        "CN=a\tb",
        "CN=a\u{2028}b",
        "CN=a,",
        "CN=a+",
    ] {
        assert!(!is_printed(bad), "{bad:?}");
    }
    assert!(is_printed(&format!("CN={}", "x".repeat(509))));
    assert!(!is_printed(&format!("CN={}", "x".repeat(510))));
    assert!(is_printed("CN=a\\00b"));
    assert!(is_printed("2.5.4.97=#0c0178"));
}

// docs/specs/security-parity AC-38
#[test]
fn a_list_splits_only_on_unescaped_semicolons() {
    assert_eq!(
        split_list(r" CN=a\;b,O=x ; ;CN=c;"),
        vec![r"CN=a\;b,O=x", "CN=c"]
    );
    assert_eq!(split_list(r"CN=a\\;CN=b"), vec![r"CN=a\\", "CN=b"]);
    assert!(split_list("").is_empty());
}
