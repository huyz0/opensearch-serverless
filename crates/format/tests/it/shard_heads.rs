//! Shard heads read and written as the Java's `ShardHead` does
//! (docs/specs/shard-head/SPEC.md, AC-1 and AC-2).

#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;

use oss_format::{FormatError, MAX_SHARD_HEAD_BYTES, MAX_WRITERS, ShardHead};

fn fixture(name: &str) -> Vec<String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/shard-heads")
        .join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("fixture {}: {e}", path.display()))
        .lines()
        .map(str::to_owned)
        .collect()
}

fn written(head: &ShardHead) -> String {
    String::from_utf8(head.to_bytes().expect("fits")).expect("utf-8")
}

#[test]
fn every_case_reads_and_writes_as_the_javas() {
    let cases = fixture("cases.txt");
    let parsed = fixture("parsed.txt");
    assert_eq!(parsed.len(), cases.len());
    let mut refused = 0;
    for (case, java) in cases.iter().zip(&parsed) {
        let rust = ShardHead::parse(case.as_bytes());
        if java == "refused" {
            refused += 1;
            assert!(
                matches!(rust, Err(FormatError::Corrupt { .. })),
                "{case}: {rust:?}"
            );
            continue;
        }
        let rust = rust.unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(written(&rust), *java, "{case}");
        assert_eq!(ShardHead::parse(java.as_bytes()).expect("again"), rust);
    }
    assert_eq!(refused, 6);
}

#[test]
fn a_head_held_by_a_process_names_it_and_its_expiry() {
    let head = ShardHead::parse(
        br#"{"index":"logs","shard":3,"term":7,"owner_node_id":"node-2","owner_ephemeral_id":"e2","lease_expires_at_millis":100,"index_uuid":"u-1"}"#,
    )
    .expect("parses");
    assert_eq!(head.term, 7);
    assert!(head.is_held_at(99));
    assert!(!head.is_held_at(100));
    assert!(head.owned_by("node-2", "e2"));
    assert!(!head.owned_by("node-2", "e3"));
    assert!(!head.owned_by("node-1", "e2"));
}

#[test]
fn truncated_and_corrupt_heads_are_refused() {
    let whole = br#"{"index":"logs","shard":0,"term":1,"owner_node_id":"n","writers":["a","b"]}"#;
    for n in 0..whole.len() {
        let cut = &whole[..n];
        assert!(ShardHead::parse(cut).is_err(), "{n} bytes");
    }
    for bad in [
        &b"[]"[..],
        b"{\"index\":\"x\",\"shard\":\"0\",\"term\":1}",
        b"{\"index\":\"x\",\"shard\":0,\"term\":1.5}",
        b"{\"index\":\"x\",\"shard\":0,\"term\":1}x",
        b"{\"index\":\"x\",\"shard\":0,\"term\":1,\"writers\":[1]}",
        b"",
    ] {
        assert!(ShardHead::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn the_writers_are_capped_and_a_head_too_long_to_read_back_is_not_written() {
    let mut head = ShardHead::parse(br#"{"index":"logs","shard":0,"term":1}"#).expect("parses");
    for i in 0..(MAX_WRITERS + 10) {
        head = head.with_writer(Some(&format!("node-{i}")));
    }
    assert_eq!(head.writers.len(), MAX_WRITERS);
    assert_eq!(head.writers.last().map(String::as_str), Some("node-73"));
    assert_eq!(head.writers.first().map(String::as_str), Some("node-10"));
    let bytes = head.to_bytes().expect("capped writers fit");
    assert_eq!(ShardHead::parse(&bytes).expect("reads back"), head);
    head.index = "x".repeat(MAX_SHARD_HEAD_BYTES);
    assert!(matches!(head.to_bytes(), Err(FormatError::TooLarge { .. })));
}

#[test]
fn a_field_repeated_is_refused_whichever_field_it_is() {
    let values = [
        ("index", "\"x\""),
        ("shard", "0"),
        ("term", "1"),
        ("owner_node_id", "\"n\""),
        ("owner_ephemeral_id", "\"e\""),
        ("lease_expires_at_millis", "5"),
        ("index_uuid", "\"u\""),
        ("writers", "[\"w\"]"),
    ];
    for (name, value) in values {
        let once = format!("{{\"index\":\"x\",\"shard\":0,\"term\":1,\"{name}\":{value}}}");
        let twice = format!(
            "{{\"index\":\"x\",\"shard\":0,\"term\":1,\"{name}\":{value},\"{name}\":{value}}}"
        );
        // A name already in the base head is repeated by the "once" form too.
        let base = matches!(name, "index" | "shard" | "term");
        assert_eq!(ShardHead::parse(once.as_bytes()).is_err(), base, "{name}");
        assert!(ShardHead::parse(twice.as_bytes()).is_err(), "{name} twice");
    }
}

#[test]
fn a_head_of_exactly_the_size_bound_reads_and_one_byte_more_is_refused() {
    let head = |pad: usize| {
        format!(
            "{{\"index\":\"x\",\"shard\":0,\"term\":1,\"pad\":\"{}\"}}",
            "p".repeat(pad)
        )
    };
    assert_eq!(MAX_SHARD_HEAD_BYTES, 16_384);
    let fixed = head(0).len();
    let at_bound = head(MAX_SHARD_HEAD_BYTES - fixed);
    assert_eq!(at_bound.len(), MAX_SHARD_HEAD_BYTES);
    assert!(ShardHead::parse(at_bound.as_bytes()).is_ok());
    let over = head(MAX_SHARD_HEAD_BYTES - fixed + 1);
    assert!(matches!(
        ShardHead::parse(over.as_bytes()),
        Err(FormatError::TooLarge { .. })
    ));
}

#[test]
fn a_sealed_head_says_so_and_an_unsealed_one_writes_as_the_javas() {
    let text = r#"{"index":"i","shard":0,"term":3,"owner_node_id":null,"owner_ephemeral_id":null,"lease_expires_at_millis":0,"index_uuid":"u","serverless_sealed":true}"#;
    let head = ShardHead::parse(text.as_bytes()).expect("parses");
    assert!(head.sealed);
    assert_eq!(written(&head), text);
    let unsealed = ShardHead {
        sealed: false,
        ..head.clone()
    };
    assert!(!written(&unsealed).contains("serverless_sealed"));
    let off = text.replace("true", "false");
    assert!(!ShardHead::parse(off.as_bytes()).expect("parses").sealed);
    let wrong = text.replace("true", "1");
    assert!(matches!(
        ShardHead::parse(wrong.as_bytes()),
        Err(FormatError::Corrupt { .. })
    ));
    let twice = text.replace("}", r#","serverless_sealed":true}"#);
    assert!(matches!(
        ShardHead::parse(twice.as_bytes()),
        Err(FormatError::Corrupt { .. })
    ));
}
