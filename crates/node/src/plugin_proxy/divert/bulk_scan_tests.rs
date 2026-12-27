use super::*;

/// Passes `body` through a scan of a bulk on `logs`, `split` bytes at a
/// time: what went out, or the refusal.
fn scan(body: &[u8], split: usize) -> Result<Vec<u8>, String> {
    let mut scan = BulkScan::new("logs");
    let mut out = Vec::new();
    for chunk in body.chunks(split.max(1)) {
        scan.pass(chunk, &mut out)?;
    }
    scan.finish(&mut out)?;
    Ok(out)
}

/// What went out before the refusal, and the refusal.
fn cut(body: &[u8], split: usize) -> (Vec<u8>, String) {
    let mut scan = BulkScan::new("logs");
    let mut out = Vec::new();
    for chunk in body.chunks(split.max(1)) {
        if let Err(why) = scan.pass(chunk, &mut out) {
            assert_eq!(scan.refused(), Some(why.as_str()));
            return (out, why);
        }
    }
    match scan.finish(&mut out) {
        Err(why) => (out, why),
        Ok(()) => panic!("not refused: {}", String::from_utf8_lossy(&out)),
    }
}

#[test]
fn a_bulk_naming_only_its_path_index_goes_through_unchanged_at_any_split() {
    let body = concat!(
        "{\"index\":{\"_id\":\"1\"}}\n{\"a\":\"{\\\"index\\\":{\\\"_index\\\":\\\"x\\\"}}\"}\n",
        "{\"create\":{\"_index\":\"logs\",\"routing\":\"r\"}}\r\n{\"b\":2}\n",
        "\n  \n",
        "{\"delete\":{\"_id\":\"1\",\"_index\":\"logs\"}}\n",
        "{\"update\":{\"_id\":\"2\",\"_source\":{\"includes\":[\"a\"]}}}\n{\"doc\":{\"c\":3}}\n",
        "{\"index\":{}}\n{\"pipeline\":\"in a source line is data\"}"
    )
    .as_bytes();
    for split in [1, 2, 3, 7, 16, 64, body.len()] {
        assert_eq!(scan(body, split).as_deref(), Ok(body), "split {split}");
    }
}

#[test]
fn an_item_naming_another_index_is_refused_before_its_line_goes_out() {
    let first = "{\"index\":{}}\n{\"a\":1}\n";
    let bad = "{\"index\":{\"_index\":\"other\"}}\n{\"a\":2}\n";
    let body = format!("{first}{bad}");
    for split in [1, 5, body.len()] {
        let (out, why) = cut(body.as_bytes(), split);
        assert_eq!(out, first.as_bytes(), "split {split}");
        assert!(why.contains("[other]"), "{why}");
    }
}

#[test]
fn every_way_of_naming_an_index_or_a_pipeline_is_refused() {
    for line in [
        // An escape spells _index.
        r#"{"index":{"_ind\u0065x":"other"}}"#,
        // A repeated key: Java's parser keeps one, the scan neither.
        r#"{"index":{"_index":"logs","_index":"other"}}"#,
        r#"{"index":{"_id":"1","_id":"2"}}"#,
        // A delete names an index too.
        r#"{"delete":{"_index":"other","_id":"1"}}"#,
        r#"{"index":{"pipeline":"p"}}"#,
        r#"{"update":{"pipeline":null}}"#,
        // An index that is not a string.
        r#"{"index":{"_index":7}}"#,
        // Two actions, the second Java would never read.
        r#"{"index":{},"index":{"_index":"other"}}"#,
        // Comments: Java's parser allows them, the scan does not.
        r#"/* c */ {"index":{"_index":"other"}}"#,
        r#"/* only a comment */"#,
        // Trailing data after the action.
        r#"{"index":{}} {"index":{"_index":"other"}}"#,
        r#"{"other":{}}"#,
        // A parameter Java does not read: Java refuses it, and a later one
        // might send an item elsewhere.
        r#"{"index":{"_type":"_doc"}}"#,
        r#"{"index":{"k1":0,"k2":0}}"#,
        r#"{"index":null}"#,
        r#"["index"]"#,
        "{}",
        "\u{feff}{\"index\":{}}",
    ] {
        let body = format!("{line}\n{{\"a\":1}}\n");
        let (out, _) = cut(body.as_bytes(), 3);
        assert!(out.is_empty(), "{line}");
    }
}

#[test]
fn a_last_line_without_a_newline_is_checked_before_it_goes_out() {
    let (out, _) = cut(b"{\"index\":{}}\n{}\n{\"index\":{\"_index\":\"x\"}}", 4);
    assert_eq!(out, b"{\"index\":{}}\n{}\n");
    assert_eq!(
        scan(b"{\"delete\":{\"_id\":\"1\"}}", 4).as_deref(),
        Ok(&b"{\"delete\":{\"_id\":\"1\"}}"[..])
    );
}

#[test]
fn an_action_line_over_its_bound_is_refused_and_a_long_source_line_streams() {
    let long = format!("{{\"index\":{{\"_id\":\"{}\"}}}}\n", "a".repeat(MAX_LINE));
    let (out, why) = cut(long.as_bytes(), 4096);
    assert!(out.is_empty());
    assert!(why.contains("longer than"), "{why}");

    let source = format!(
        "{{\"index\":{{}}}}\n{{\"a\":\"{}\"}}\n",
        "b".repeat(4 * MAX_LINE)
    );
    let mut scan = BulkScan::new("logs");
    let mut out = Vec::new();
    let mut most = 0;
    for chunk in source.as_bytes().chunks(1024) {
        scan.pass(chunk, &mut out).unwrap();
        most = most.max(scan.line.len());
    }
    scan.finish(&mut out).unwrap();
    assert_eq!(out, source.as_bytes());
    assert!(most < 64, "a source line is never held: {most}");
}

#[test]
fn a_refused_scan_refuses_whatever_comes_after() {
    let mut scan = BulkScan::new("logs");
    let mut out = Vec::new();
    assert!(
        scan.pass(b"{\"index\":{\"pipeline\":\"p\"}}\n", &mut out)
            .is_err()
    );
    assert!(scan.pass(b"{\"a\":1}\n", &mut out).is_err());
    assert!(scan.finish(&mut out).is_err());
    assert!(out.is_empty());
}
