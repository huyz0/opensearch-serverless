//! The shard state file against one stock 3.10.0 wrote
//! (`fixtures/java-state-0.st`, see `fixtures/README.md`).

use std::fs;

use oss_format::smile_from_json;

use super::*;

const JAVA: &[u8] = include_bytes!("fixtures/java-state-0.st");
/// Where the SMILE header's flags byte sits in the fixture: after the
/// codec header (4 + 1 + 5 + 4 bytes), the content type, and `:)\n`.
const SMILE_FLAGS_AT: usize = 4 + 1 + 5 + 4 + 4 + 3;

fn java_state() -> ShardState {
    ShardState {
        primary: true,
        index_uuid: "aD1Eh5xSQZGZcK1oTMEpWw".to_owned(),
        allocation_id: Some("PB1KizYZQBiJ0n86BXmbtA".to_owned()),
    }
}

fn temp() -> oss_testkit::TempDir {
    oss_testkit::TempDir::new("stock-shard-state")
}

/// `bytes` with its footer's checksum made over its body again.
fn rechecked(mut bytes: Vec<u8>) -> Vec<u8> {
    let at = bytes.len().saturating_sub(8);
    let crc = crc32fast::hash(&bytes[..at]);
    bytes[at..].copy_from_slice(&u64::from(crc).to_be_bytes());
    bytes
}

#[test]
fn a_java_state_file_reads() {
    assert_eq!(decode(JAVA), Ok(java_state()));
}

#[test]
fn a_state_is_written_as_java_writes_it_but_for_the_smile_flags() {
    let ours = encode(&java_state()).expect("encodes");
    // Jackson announces shared names and raw binary in the header's flags
    // byte; this writer shares nothing, which the flags say, and Jackson
    // reads either way.
    let mut java = JAVA.to_vec();
    java[SMILE_FLAGS_AT] = ours[SMILE_FLAGS_AT];
    assert_eq!(ours, rechecked(java));
}

#[test]
fn a_copy_with_no_allocation_id_round_trips() {
    let state = ShardState {
        primary: false,
        index_uuid: "u".to_owned(),
        allocation_id: None,
    };
    assert_eq!(decode(&encode(&state).expect("encodes")), Ok(state));
}

#[test]
fn damaged_files_are_refused_by_name() {
    let mut flipped = JAVA.to_vec();
    flipped[30] ^= 1;
    assert_eq!(decode(&flipped), Err("checksum failed".to_owned()));
    assert!(decode(&JAVA[..10]).is_err());
    let mut json = JAVA.to_vec();
    json[17] = 0;
    assert!(decode(&rechecked(json)).unwrap_err().contains("not SMILE"));
    let mut codec = JAVA.to_vec();
    codec[5] = b'S';
    assert!(decode(&rechecked(codec)).unwrap_err().contains("codec"));
    let mut version = JAVA.to_vec();
    version[13] = 2;
    assert!(decode(&rechecked(version)).unwrap_err().contains("version"));
    let mut header = JAVA.to_vec();
    header[0] = 0;
    assert!(decode(&rechecked(header)).unwrap_err().contains("header"));
    let mut footer = JAVA.to_vec();
    let at = footer.len().saturating_sub(16);
    footer[at] = 0;
    assert!(decode(&rechecked(footer)).unwrap_err().contains("footer"));
}

#[test]
fn documents_missing_a_field_are_refused() {
    let without = |json: &str| {
        let mut out = Vec::new();
        out.extend_from_slice(&HEADER_MAGIC.to_be_bytes());
        out.push(5);
        out.extend_from_slice(b"state");
        out.extend_from_slice(&VERSION.to_be_bytes());
        out.extend_from_slice(&SMILE.to_be_bytes());
        smile_from_json(json.as_bytes(), &limits(), &mut out).expect("smile");
        out.extend_from_slice(&FOOTER_MAGIC.to_be_bytes());
        out.extend_from_slice(&[0; 12]);
        decode(&rechecked(out)).unwrap_err()
    };
    assert!(without(r#"{"index_uuid":"u"}"#).contains("[primary]"));
    assert!(without(r#"{"primary":true}"#).contains("[index_uuid]"));
    assert!(without(r#"{"primary":true,"index_uuid":"u","allocation_id":{}}"#).contains("[id]"));
    let null = r#"{"primary":true,"index_uuid":"u","allocation_id":null}"#;
    let mut out = Vec::new();
    out.extend_from_slice(&JAVA[..18]);
    smile_from_json(null.as_bytes(), &limits(), &mut out).expect("smile");
    out.extend_from_slice(&FOOTER_MAGIC.to_be_bytes());
    out.extend_from_slice(&[0; 12]);
    assert_eq!(decode(&rechecked(out)).map(|s| s.allocation_id), Ok(None));
}

#[test]
fn a_copy_with_no_state_reads_none() {
    let dir = temp();
    assert_eq!(read(dir.path()).expect("reads"), None);
    fs::create_dir_all(dir.path().join(STATE_DIR)).expect("dir");
    fs::write(
        dir.path().join(STATE_DIR).join("retention-leases-0.st"),
        b"x",
    )
    .expect("file");
    fs::write(dir.path().join(STATE_DIR).join("state-x.st"), b"x").expect("file");
    assert_eq!(read(dir.path()).expect("reads"), None);
}

#[test]
fn each_new_state_is_the_next_generation_and_the_older_ones_go() {
    let dir = temp();
    let states = dir.path().join(STATE_DIR);
    let mut state = java_state();
    write(dir.path(), &state).expect("writes");
    write(dir.path(), &state).expect("an unchanged state is not written again");
    assert!(states.join("state-0.st").exists());
    state.primary = false;
    write(dir.path(), &state).expect("writes");
    assert!(!states.join("state-0.st").exists());
    assert!(states.join("state-1.st").exists());
    assert_eq!(read(dir.path()).expect("reads"), Some(state.clone()));
    // Java's file beside ours, a newer generation: it is the state.
    fs::write(states.join("state-7.st"), JAVA).expect("file");
    assert_eq!(read(dir.path()).expect("reads"), Some(java_state()));
    write(dir.path(), &state).expect("writes");
    let names: Vec<_> = fs::read_dir(&states)
        .expect("lists")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("state-8.st")]);
    // A temporary file a crash left goes with the next write; other files
    // stay.
    fs::write(states.join("state-9.st.tmp"), b"half").expect("file");
    fs::write(states.join("retention-leases-0.st"), b"x").expect("file");
    state.primary = true;
    write(dir.path(), &state).expect("writes");
    let mut names: Vec<_> = fs::read_dir(&states)
        .expect("lists")
        .map(|e| e.expect("entry").file_name())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            std::ffi::OsString::from("retention-leases-0.st"),
            std::ffi::OsString::from("state-9.st")
        ]
    );
}

#[test]
fn a_newest_state_that_does_not_read_is_an_error() {
    let dir = temp();
    write(dir.path(), &java_state()).expect("writes");
    let states = dir.path().join(STATE_DIR);
    fs::write(states.join("state-3.st"), b"not a state").expect("file");
    let err = read(dir.path()).expect_err("refused");
    assert!(err.to_string().contains("state-3.st"), "{err}");
    let big = vec![0u8; usize::try_from(MAX_FILE).expect("fits") + 1];
    fs::write(states.join("state-4.st"), big).expect("file");
    assert!(
        read(dir.path())
            .expect_err("refused")
            .to_string()
            .contains("past")
    );
}
