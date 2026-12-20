//! docs/specs/ebs-accept AC-4: a settings update never takes an `ebs`
//! index's `index.serverless.copies.min` under two, and refuses the whole
//! request before it writes any index.

use super::*;

/// Index `e`, made on node disks beside the rig's plain index `a`.
fn with_ebs_index(r: &Rig) {
    let mut record = oss_format::IndexRecord::new("e", "ue", 1);
    record.format = oss_format::EBS_FORMAT;
    record.settings = br#"{"index.serverless.storage.mode":"ebs"}"#;
    descriptors(&r.store)
        .create(&record, 1, &mut vec![0u8; BUF])
        .expect("creates");
}

fn settings_of(r: &Rig, name: &str) -> String {
    let mut buf = vec![0u8; BUF];
    match descriptors(&r.store)
        .resolve(name, &mut buf)
        .expect("reads")
        .target
    {
        Target::Index(rec) => String::from_utf8_lossy(rec.settings).into_owned(),
        _ => panic!("an index"),
    }
}

#[test]
fn an_ebs_index_keeps_two_copies_or_more() {
    let r = rig();
    with_ebs_index(&r);
    let one = r#"{"index.serverless.copies.min":1}"#;
    let refused = call(&r, "PUT", "/e/_settings", Some(one));
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused.text().contains("ebs index needs"),
        "{}",
        refused.text()
    );

    let both = call(&r, "PUT", "/a,e/_settings", Some(one));
    assert_eq!(both.status, 400, "{}", both.text());
    assert!(
        !settings_of(&r, "a").contains("copies"),
        "the plain index is not written either: {}",
        settings_of(&r, "a")
    );

    let plain = call(&r, "PUT", "/a/_settings", Some(one));
    assert_eq!(
        plain.status,
        200,
        "a plain index takes one: {}",
        plain.text()
    );
    let three = call(
        &r,
        "PUT",
        "/e/_settings",
        Some(r#"{"index.serverless.copies.min":3}"#),
    );
    assert_eq!(three.status, 200, "{}", three.text());
    assert!(
        settings_of(&r, "e").contains("copies"),
        "{}",
        settings_of(&r, "e")
    );
}
