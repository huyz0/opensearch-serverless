//! docs/specs/manifest-docs AC-1: the commit manifest's live document count.

use oss_format::{CommitManifest, ManifestEntry, encode_manifest, encode_manifest_with_docs};

fn files() -> Vec<ManifestEntry<'static>> {
    vec![ManifestEntry {
        name: "_0.si",
        location: oss_format::FileLocation::Whole { term_dir: "t=3" }.encode(),
        length: 10,
    }]
}

#[test]
fn a_count_round_trips_and_sits_between_the_lengths_and_the_ordinals() {
    let bytes =
        encode_manifest_with_docs(3, Some("n1"), &files(), 4, 2, None, Some(1_234)).unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(text.find("\"lengths\"").unwrap() < text.find("\"docs\":1234").unwrap());
    assert!(text.find("\"docs\"").unwrap() < text.find("\"wal_ordinal\"").unwrap());
    assert_eq!(CommitManifest::parse(&bytes).unwrap().docs, 1_234);
    let zero = encode_manifest_with_docs(3, None, &files(), -1, -1, None, Some(0)).unwrap();
    assert_eq!(CommitManifest::parse(&zero).unwrap().docs, 0);
}

#[test]
fn a_manifest_without_the_key_has_an_unknown_count() {
    let plain = encode_manifest(3, Some("n1"), &files(), 4, -1).unwrap();
    assert!(!std::str::from_utf8(&plain).unwrap().contains("docs"));
    assert_eq!(CommitManifest::parse(&plain).unwrap().docs, -1);
    let none = encode_manifest_with_docs(3, Some("n1"), &files(), 4, -1, None, None).unwrap();
    assert_eq!(plain, none);
}

#[test]
fn a_count_that_is_not_a_whole_number_is_refused() {
    for bad in ["-1", "1.5", "\"7\"", "null", "[]"] {
        let text = format!(
            r#"{{"term":1,"files":{{"_0.si":"{}"}},"docs":{bad}}}"#,
            oss_format::FileLocation::Whole { term_dir: "t=1" }.encode()
        );
        assert!(CommitManifest::parse(text.as_bytes()).is_err(), "{bad}");
    }
}
