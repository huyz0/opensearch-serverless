//! The retention lease file against one stock 3.10.0 wrote
//! (`fixtures/java-retention-leases-1.st`, see `fixtures/README.md`).

use std::fs;

use super::super::state_file::STATE_DIR;
use super::*;

const JAVA: &[u8] = include_bytes!("fixtures/java-retention-leases-1.st");

fn lease(id: &str, seq_no: i64) -> RetentionLease {
    RetentionLease::new(id, seq_no, 1_798_594_504_141, "peer recovery").expect("lease")
}

fn java_leases() -> RetentionLeases {
    RetentionLeases::new(
        1,
        2,
        vec![
            lease("peer_recovery/8-a1k6kCQGCYQ_rqQnItbw", 0),
            lease("peer_recovery/w06bkoZpTSyabKaxsQ6KCQ", 0),
        ],
    )
    .expect("leases")
}

fn temp() -> oss_testkit::TempDir {
    oss_testkit::TempDir::new("stock-lease-state")
}

#[test]
fn a_java_lease_file_reads_and_ours_reads_back() {
    assert_eq!(decode(JAVA), Ok(java_leases()));
    let ours = encode(&java_leases()).expect("encodes");
    assert_eq!(decode(&ours), Ok(java_leases()));
    let empty = RetentionLeases::default();
    assert_eq!(decode(&encode(&empty).expect("encodes")), Ok(empty));
}

#[test]
fn a_document_java_would_refuse_is_refused() {
    let refused = |json: &str| {
        let bytes = format().encode(json.as_bytes()).expect("frames");
        decode(&bytes).expect_err("refused")
    };
    assert!(refused(r#"{"primary_term":1,"version":0}"#).contains("[leases]"));
    assert!(refused(r#"{"version":0,"leases":[]}"#).contains("[primary_term]"));
    assert!(refused(r#"{"primary_term":0,"version":0,"leases":[]}"#).contains("positive"));
    let no_source = r#"{"primary_term":1,"version":0,"leases":[{"id":"a","retaining_sequence_number":0,"timestamp":0}]}"#;
    assert!(refused(no_source).contains("[source]"));
    let twice = r#"{"primary_term":1,"version":0,"leases":[
        {"id":"a","retaining_sequence_number":0,"timestamp":0,"source":"s"},
        {"id":"a","retaining_sequence_number":1,"timestamp":0,"source":"s"}]}"#;
    assert!(refused(twice).contains("duplicate"));
    assert!(decode(&JAVA[..20]).is_err());
}

#[test]
fn leases_persist_once_a_superseding_set_is_taken() {
    let dir = temp();
    let states = dir.path().join(STATE_DIR);
    let mut held = Leases::load(dir.path()).expect("loads none");
    assert_eq!(held.current(), &RetentionLeases::default());
    // A fresh copy writes its empty set, as Java's recovery does.
    held.persist(dir.path()).expect("persists");
    assert!(states.join("retention-leases-0.st").exists());
    // What was persisted is not written again, whatever the disk holds.
    fs::remove_file(states.join("retention-leases-0.st")).expect("removed");
    held.persist(dir.path()).expect("nothing new");
    assert!(fs::read_dir(&states).expect("lists").next().is_none());
    held.take(java_leases());
    let older = RetentionLeases::new(1, 1, vec![lease("x", 3)]).expect("leases");
    held.take(older);
    assert_eq!(held.current(), &java_leases());
    held.persist(dir.path()).expect("persists");
    let names: Vec<_> = fs::read_dir(&states)
        .expect("lists")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(
        names,
        vec![std::ffi::OsString::from("retention-leases-0.st")]
    );
    assert_eq!(
        Leases::load(dir.path()).expect("loads").current(),
        &java_leases()
    );
    // Java's own file is read as the newest.
    fs::write(states.join("retention-leases-5.st"), JAVA).expect("file");
    assert_eq!(read(dir.path()).expect("reads"), Some(java_leases()));
    fs::write(states.join("retention-leases-6.st"), b"bad").expect("file");
    assert!(Leases::load(dir.path()).is_err());
}

#[test]
fn leases_cross_the_wire_both_ways() {
    let wire = set_to_wire(&java_leases());
    assert_eq!(wire.leases[0].source, "peer recovery");
    assert_eq!(from_wire(&wire), Ok(java_leases()));
    let mut bad = wire;
    bad.leases[1].id = bad.leases[0].id.clone();
    assert!(from_wire(&bad).expect_err("refused").contains("duplicate"));
}
