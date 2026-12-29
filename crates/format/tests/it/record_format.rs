//! An index record's `format`: the tripwire an `ebs` index's record carries
//! so a reader that does not know it refuses the record
//! (docs/specs/ebs-accept/SPEC.md, AC-1 and AC-2).

#![allow(clippy::disallowed_methods)]

use oss_format::{DescriptorRecord, EBS_FORMAT, IndexRecord, NameRecord, PLAIN_FORMAT};

fn written(record: &IndexRecord<'_>) -> String {
    let mut buf = vec![0u8; 4096];
    let n = record.write(&mut buf).unwrap();
    buf.truncate(n);
    String::from_utf8(buf).unwrap()
}

// docs/specs/ebs-accept AC-1
#[test]
fn a_plain_record_writes_as_before_and_an_ebs_one_carries_its_format() {
    let plain = IndexRecord::new("logs", "u1", 1);
    assert_eq!(plain.format, PLAIN_FORMAT);
    let text = written(&plain);
    assert!(!text.contains("format"), "{text}");
    let settings = br#"{"index.serverless.storage.mode":"ebs"}"#;
    let ebs = IndexRecord {
        settings,
        format: EBS_FORMAT,
        ..IndexRecord::new("logs", "u1", 1)
    };
    let text = written(&ebs);
    assert!(text.ends_with(r#""format":2}"#), "{text}");
    let NameRecord::Index(read) = NameRecord::parse(text.as_bytes()).unwrap() else {
        panic!("an index");
    };
    assert_eq!(read, ebs);
    assert!(DescriptorRecord::parse(text.as_bytes()).is_ok());
}

// docs/specs/ebs-accept AC-2
#[test]
fn a_format_this_build_does_not_know_is_refused_by_every_reader() {
    for format in ["3", "0", "-1", r#""2""#, "2.5"] {
        let text = format!(
            r#"{{"name":"logs","uuid":"u1","number_of_shards":1,"settings":{{}},"format":{format}}}"#
        );
        assert!(NameRecord::parse(text.as_bytes()).is_err(), "{format}");
        assert!(NameRecord::index_only(text.as_bytes()).is_err(), "{format}");
        assert!(
            DescriptorRecord::parse(text.as_bytes()).is_err(),
            "{format}"
        );
    }
    let unknown = IndexRecord {
        format: 3,
        ..IndexRecord::new("logs", "u1", 1)
    };
    assert!(unknown.write(&mut [0u8; 4096]).is_err(), "never written");
}
