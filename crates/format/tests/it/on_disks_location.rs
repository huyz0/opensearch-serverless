//! The on-disks location form (docs/specs/ebs-accept, EA-vii).

use oss_format::FileLocation;

#[test]
fn an_on_disks_location_has_no_hash_and_round_trips() {
    let on_disks = FileLocation::OnDisks {
        term_dir: "t=4",
        blob: "_0-9.seg",
        offset: 40,
        length: 7,
    };
    let text = on_disks.encode();
    assert_eq!(text, "t=4/_0-9.seg@40:7");
    assert_eq!(FileLocation::parse(&text), Ok(on_disks));
    assert_eq!(on_disks.range(), Some((40, 7)));
    // What an older parser sees: a packed location with no '#', which it refuses.
    assert!(!text.contains('#'));
    for bad in [
        "t=4/x@1",
        "t=4/x@:2",
        "t=4/@1:2",
        "t=4/x@+1:2",
        "t=4/x@01:2",
        "/x@1:2",
    ] {
        assert!(FileLocation::parse(bad).is_err(), "{bad}");
    }
}
