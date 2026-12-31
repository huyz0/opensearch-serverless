//! The move a slot seal names, beside the seal in an index's settings.

use oss_format::IndexRecord;

#[test]
fn a_seal_names_its_move_only_as_a_parsed_value() {
    let with = |settings: &'static [u8]| IndexRecord {
        settings,
        ..IndexRecord::new("a", "u", 1)
    };
    let named = with(br#"{"index.serverless.slot_sealed":"true","index.serverless.sealed_by_move":"0-9-b-3-17"}"#);
    assert_eq!(named.sealed_by_move().as_deref(), Some("0-9-b-3-17"));
    assert!(named.slot_sealed());
    let nested = with(br#"{"index":{"serverless":{"sealed_by_move":"m"}}}"#);
    assert_eq!(nested.sealed_by_move().as_deref(), Some("m"));
    for none in [
        &br#"{"index.serverless.slot_sealed":"true"}"#[..],
        br#"{"index.serverless.sealed_by_move":""}"#,
        br#"{"index.serverless.sealed_by_move":["m"]}"#,
        br#"{"index.serverless.sealed_by_move":"m""#,
    ] {
        assert_eq!(
            with(none).sealed_by_move(),
            None,
            "{}",
            String::from_utf8_lossy(none)
        );
    }
}
