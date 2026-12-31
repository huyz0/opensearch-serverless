//! docs/specs/serverless-clusters/SPEC.md AC-30: a bucket member's seal for
//! a move, kept only in the JSON encoding.

use oss_format::{BucketManifest, BucketMember, ManifestCodec, parse_bucket_member};

fn sealed_sample() -> BucketManifest {
    BucketManifest::empty("b-1")
        .unwrap()
        .at_term(4)
        .unwrap()
        .with_member(
            "uuid-a",
            BucketMember::first("alpha", None)
                .unwrap()
                .with_sealed(true),
        )
        .unwrap()
        .with_member("uuid-b", BucketMember::first("beta", None).unwrap())
        .unwrap()
}

// AC-30
#[test]
fn a_sealed_member_round_trips_in_json_and_says_so_only_when_sealed() {
    let manifest = sealed_sample();
    assert!(manifest.any_sealed());
    let bytes = manifest.encode().unwrap();
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert_eq!(
        text,
        r#"{"bucket":"b-1","term":4,"members":{"uuid-a":{"index":"alpha","serverless_sealed":true},"uuid-b":{"index":"beta"}}}"#
    );
    assert_eq!(BucketManifest::parse(&bytes).unwrap(), manifest);
    let a = parse_bucket_member(&bytes, "uuid-a")
        .unwrap()
        .member
        .unwrap();
    assert!(a.sealed);
    let b = parse_bucket_member(&bytes, "uuid-b")
        .unwrap()
        .member
        .unwrap();
    assert!(!b.sealed);
    // Lifted, the member writes as before.
    let lifted = manifest
        .clone()
        .with_member("uuid-a", a.with_sealed(false))
        .unwrap();
    assert!(!lifted.any_sealed());
    assert!(
        !String::from_utf8(lifted.encode().unwrap())
            .unwrap()
            .contains("sealed")
    );
}

// AC-30
#[test]
fn a_seal_keeps_the_version_and_a_commit_keeps_the_seal() {
    let commit = br#"{"generation":1,"term":1,"files":{}}"#.to_vec();
    let member = BucketMember::first("alpha", None)
        .unwrap()
        .with_sealed(true);
    assert_eq!(member.version, 0);
    let advanced = member.advance(commit).unwrap();
    assert!(advanced.sealed, "a commit drops the seal");
    assert_eq!(advanced.version, 1);
    assert_eq!(advanced.with_sealed(false).version, 1);
}

// AC-30
#[test]
fn a_sealed_member_is_never_written_compact() {
    let manifest = sealed_sample();
    for codec in [ManifestCodec::None, ManifestCodec::Zstd] {
        assert!(manifest.encode_compact(codec).is_err());
        assert!(manifest.encode_compact_auto(codec).is_err());
    }
}

// AC-30
#[test]
fn a_seal_that_is_not_one_boolean_is_refused() {
    for member in [
        r#"{"index":"a","serverless_sealed":"yes"}"#,
        r#"{"index":"a","serverless_sealed":true,"serverless_sealed":false}"#,
        r#"{"index":"a","serverless_sealed":null}"#,
    ] {
        let value = format!(r#"{{"bucket":"b-1","term":1,"members":{{"u":{member}}}}}"#);
        assert!(
            parse_bucket_member(value.as_bytes(), "u").is_err(),
            "{member}"
        );
        assert!(BucketManifest::parse(value.as_bytes()).is_err(), "{member}");
    }
    let value =
        br#"{"bucket":"b-1","term":1,"members":{"u":{"index":"a","serverless_sealed":false}}}"#;
    assert!(
        !parse_bucket_member(value, "u")
            .unwrap()
            .member
            .unwrap()
            .sealed
    );
}
