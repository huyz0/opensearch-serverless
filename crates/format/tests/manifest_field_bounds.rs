//! The commit manifest's `field_bounds`: keyword term bounds and absent
//! fields, beside the Java's `digest` that it leaves untouched.

use oss_format::{
    CommitManifest, DigestBound, DigestField, DigestType, FieldBounds, KeywordBound,
    MAX_ABSENT_FIELDS, MAX_BOUND_BYTES, MAX_FIELD_BOUNDS_BYTES, PruningDigest,
    encode_manifest_with_digest,
};

fn bound(name: &str, min: &str, max: &str) -> KeywordBound {
    KeywordBound {
        name: name.to_owned(),
        min: min.to_owned(),
        max: max.to_owned(),
    }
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
fn keyword_bounds_and_absent_fields_round_trip() {
    let bounds = FieldBounds::new(
        vec![bound("region", "ap", "us"), bound("env", "dev", "prod")],
        vec!["z".to_owned(), "a".to_owned()],
    );
    let digest = PruningDigest::new(vec![numeric()]).with_bounds(bounds);
    let bytes = encode(&digest);
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(text.contains(r#""field_bounds":{"keywords":{"env":{"min":"dev","max":"prod"},"region":{"min":"ap","max":"us"}},"absent":["a","z"]}"#), "{text}");
    let parsed = CommitManifest::parse(&bytes).unwrap().digest.unwrap();
    assert_eq!(parsed, digest);
    assert_eq!(parsed.bounds().keyword("env").unwrap().max, "prod");
    assert!(parsed.bounds().is_absent("a") && !parsed.bounds().is_absent("env"));
}

#[test]
fn bounds_without_numeric_fields_still_parse_as_a_digest() {
    let digest =
        PruningDigest::default().with_bounds(FieldBounds::new(vec![bound("k", "a", "b")], vec![]));
    let bytes = encode(&digest);
    assert!(
        !String::from_utf8(bytes.clone())
            .unwrap()
            .contains(r#""digest""#)
    );
    let parsed = CommitManifest::parse(&bytes).unwrap().digest.unwrap();
    assert!(parsed.fields().is_empty());
    assert_eq!(parsed.bounds().keyword("k").unwrap().min, "a");
}

#[test]
fn a_manifest_without_bounds_is_written_as_before() {
    let digest = PruningDigest::new(vec![numeric()]);
    let text = String::from_utf8(encode(&digest)).unwrap();
    assert!(!text.contains("field_bounds"), "{text}");
    assert!(
        CommitManifest::parse(text.as_bytes())
            .unwrap()
            .digest
            .unwrap()
            .bounds()
            .is_empty()
    );
}

#[test]
fn unknown_keys_and_inverted_bounds_are_dropped_not_misread() {
    let text = r#"{"term":1,"files":{},"field_bounds":{"x":1,"keywords":{"ok":{"min":"a","max":"b","y":2},"inverted":{"min":"z","max":"a"},"number":{"min":1,"max":2},"lone":{"min":"a"}},"absent":["f",3,"g"]}}"#;
    let digest = CommitManifest::parse(text.as_bytes())
        .unwrap()
        .digest
        .unwrap();
    assert!(digest.bounds().keyword("ok").is_some());
    for dropped in ["inverted", "number", "lone"] {
        assert!(digest.bounds().keyword(dropped).is_none(), "{dropped}");
    }
    assert!(digest.bounds().is_absent("f") && digest.bounds().is_absent("g"));
}

#[test]
fn long_bounds_and_too_many_names_are_left_out() {
    let long = "x".repeat(MAX_BOUND_BYTES + 1);
    let bounds = FieldBounds::new(
        vec![
            bound("long_min", &long, "z"),
            bound("long_max", "a", &long),
            bound("fits", "a", &"y".repeat(MAX_BOUND_BYTES)),
        ],
        (0..MAX_ABSENT_FIELDS + 10)
            .map(|i| format!("f{i:04}"))
            .collect(),
    );
    assert!(bounds.keyword("long_min").is_none() && bounds.keyword("long_max").is_none());
    assert!(bounds.keyword("fits").is_some());
    assert_eq!(bounds.absent().len(), MAX_ABSENT_FIELDS);
}

#[test]
fn the_object_never_passes_its_byte_cap() {
    let many = (0..400)
        .map(|i| bound(&format!("field_{i:04}"), "aaaaaaaa", "zzzzzzzz"))
        .collect();
    let digest = PruningDigest::default().with_bounds(FieldBounds::new(many, vec![]));
    let text = String::from_utf8(encode(&digest)).unwrap();
    let start = text.find("\"field_bounds\":").unwrap();
    assert!(
        text.len() - start <= MAX_FIELD_BOUNDS_BYTES + 64,
        "{}",
        text.len() - start
    );
    assert!(!digest.bounds().keywords().is_empty());
}

#[test]
fn a_union_keeps_what_both_commits_allow() {
    let one = PruningDigest::default().with_bounds(FieldBounds::new(
        vec![bound("k", "c", "f"), bound("only_one", "a", "b")],
        vec!["gone".to_owned(), "both".to_owned()],
    ));
    let two = PruningDigest::default().with_bounds(FieldBounds::new(
        vec![bound("k", "a", "d")],
        vec!["both".to_owned()],
    ));
    let union = one.union(&two);
    let k = union.bounds().keyword("k").unwrap();
    assert_eq!((k.min.as_str(), k.max.as_str()), ("a", "f"));
    assert!(union.bounds().keyword("only_one").is_none());
    assert!(union.bounds().is_absent("both") && !union.bounds().is_absent("gone"));
}

/// docs/specs/prune-field-bounds AC-6: what 20 keyword fields of 12-byte
/// names and values add to a register.
#[test]
fn twenty_short_keyword_fields_add_a_measured_number_of_bytes() {
    let twenty = (0..20)
        .map(|i| bound(&format!("field_{i:06}"), "aaaaaaaaaaaa", "zzzzzzzzzzzz"))
        .collect();
    let plain = encode(&PruningDigest::new(vec![numeric()]));
    let bounded =
        encode(&PruningDigest::new(vec![numeric()]).with_bounds(FieldBounds::new(twenty, vec![])));
    assert_eq!(bounded.len() - plain.len(), 1_222);
}
