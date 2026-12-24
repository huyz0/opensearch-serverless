use super::*;
use crate::TempDir;

const HEADER: &str = "seq\tconn\tto_node\tdirection\tkind\taction\trequest_id\tversion\tstatus\tcompressed\tbytes\tfile\n";

fn write_set(dir: &Path, rows: &str) {
    std::fs::create_dir_all(dir.join("frames")).unwrap();
    std::fs::write(dir.join("manifest.tsv"), format!("{HEADER}{rows}")).unwrap();
}

#[test]
fn reads_rows_and_pairs_a_response_with_its_request() {
    let tmp = TempDir::new("stock-fixtures");
    write_set(
        tmp.path(),
        "1\t3\t1\tout\trequest\ta:b[s]\t9\t3100099\t0\t0\t4\tframes/1.bin\n\
         2\t4\t1\tin\tresponse\ta:b[s]\t9\t3100099\t1\t0\t2\tframes/2.bin\n\
         3\t3\t1\tin\terror\ta:b[s]\t9\t3100099\t3\t0\t2\tframes/3.bin\n",
    );
    std::fs::write(tmp.path().join("frames/1.bin"), b"ES\0\0").unwrap();
    let set = FixtureSet::open(tmp.path()).unwrap();
    assert_eq!(set.entries().len(), 3);
    let request = set.frames("a:b[s]", Kind::Request).next().unwrap();
    assert_eq!(request.direction, Direction::Out);
    // Row 2 is on another connection; row 3 answers on the same one.
    assert_eq!(set.response_to(request).map(|e| e.seq), Some(3));
    assert_eq!(set.bytes(request).unwrap(), b"ES\0\0");
}

#[test]
fn a_frame_of_another_length_than_the_manifest_is_refused() {
    let tmp = TempDir::new("stock-fixtures");
    write_set(
        tmp.path(),
        "1\t1\t0\tout\trequest\ta\t1\t3100099\t0\t0\t5\tframes/1.bin\n",
    );
    std::fs::write(tmp.path().join("frames/1.bin"), b"ES").unwrap();
    let set = FixtureSet::open(tmp.path()).unwrap();
    let err = set.bytes(&set.entries()[0]).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn a_malformed_manifest_names_its_line() {
    let cases = [
        (
            "1\t1\t0\tsideways\trequest\ta\t1\t1\t0\t0\t1\tf\n",
            "direction",
        ),
        ("1\t1\t0\tout\tping\ta\t1\t1\t0\t0\t1\tf\n", "kind"),
        ("1\t1\t0\tout\trequest\ta\tx\t1\t0\t0\t1\tf\n", "request_id"),
        (
            "1\t1\t0\tout\trequest\ta\t1\t1\t0\t0\t1\t../escape\n",
            "not inside",
        ),
        ("1\t1\t0\tout\trequest\n", "columns"),
    ];
    for (row, what) in cases {
        let tmp = TempDir::new("stock-fixtures");
        write_set(tmp.path(), row);
        let err = FixtureSet::open(tmp.path()).unwrap_err().to_string();
        assert!(err.contains("line 2") && err.contains(what), "{err}");
    }
    let tmp = TempDir::new("stock-fixtures");
    std::fs::write(tmp.path().join("manifest.tsv"), "seq\tconn\n").unwrap();
    assert!(
        FixtureSet::open(tmp.path())
            .unwrap_err()
            .to_string()
            .contains("header")
    );
}

#[test]
fn the_committed_recording_opens_and_every_frame_reads() {
    let set = FixtureSet::recorded("3.10.0", "three-nodes").unwrap();
    assert!(!set.entries().is_empty());
    for entry in set.entries() {
        set.bytes(entry).unwrap();
        if entry.kind == Kind::Request {
            assert!(!entry.action.is_empty());
        }
    }
    assert!(
        set.cluster_state_json("two-indices")
            .unwrap()
            .contains("rig-a")
    );
}
