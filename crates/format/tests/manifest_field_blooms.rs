//! The commit manifest's `field_blooms`: a term filter a low-cardinality
//! field, beside `digest` and `field_bounds`, which it leaves untouched.

use oss_format::{
    CommitManifest, DigestBound, DigestField, DigestType, FieldBloom, FieldBlooms, FieldBounds,
    KeywordBound, PruningDigest, TermBloom, encode_manifest_with_digest,
};

fn blooms() -> FieldBlooms {
    let terms = [b"eu".as_slice(), b"us".as_slice(), b"ap".as_slice()];
    FieldBlooms::new(vec![FieldBloom {
        name: "region".to_owned(),
        terms: 3,
        bloom: TermBloom::build(3, terms),
    }])
}

fn encode(digest: &PruningDigest) -> Vec<u8> {
    encode_manifest_with_digest(1, None, &[], -1, -1, Some(digest)).unwrap()
}

fn numeric() -> DigestField {
    DigestField {
        name: "n".to_owned(),
        ty: DigestType::Long,
        min: DigestBound::Int(1),
        max: DigestBound::Int(9),
        format: None,
        locale: None,
    }
}

#[test]
fn filters_round_trip_beside_the_digest_and_the_bounds() {
    let bounds = FieldBounds::new(
        vec![KeywordBound {
            name: "region".into(),
            min: "ap".into(),
            max: "us".into(),
        }],
        vec![],
    );
    let digest = PruningDigest::new(vec![numeric()])
        .with_bounds(bounds)
        .with_blooms(blooms());
    let bytes = encode(&digest);
    let parsed = CommitManifest::parse(&bytes).unwrap().digest.unwrap();
    assert_eq!(parsed, digest);
    assert!(
        parsed
            .blooms()
            .field("region")
            .unwrap()
            .bloom
            .may_contain(b"eu")
    );
}

#[test]
fn filters_alone_parse_as_a_digest_and_a_manifest_without_them_is_as_before() {
    let digest = PruningDigest::default().with_blooms(blooms());
    let bytes = encode(&digest);
    let parsed = CommitManifest::parse(&bytes).unwrap().digest.unwrap();
    assert_eq!(parsed.blooms(), &blooms());
    let plain = String::from_utf8(encode(&PruningDigest::new(vec![numeric()]))).unwrap();
    assert!(!plain.contains("field_blooms"), "{plain}");
}

#[test]
fn a_malformed_key_gives_no_filters_never_an_error() {
    for bad in [
        r#","field_blooms":5"#,
        r#","field_blooms":{"h":"other","fields":{}}"#,
        r#","field_blooms":{"h":"fnv1","fields":{"r":{"n":1,"bits":64,"k":8,"b":"nope"}}}"#,
    ] {
        let base = String::from_utf8(encode(&PruningDigest::new(vec![numeric()]))).unwrap();
        let text = format!("{}{bad}}}", base.strip_suffix('}').unwrap());
        let parsed = CommitManifest::parse(text.as_bytes()).unwrap();
        assert!(parsed.digest.is_none_or(|d| d.blooms().is_empty()), "{bad}");
    }
}

#[test]
fn a_union_drops_the_filters() {
    let a = PruningDigest::new(vec![numeric()]).with_blooms(blooms());
    assert!(a.union(&a.clone()).blooms().is_empty());
}
