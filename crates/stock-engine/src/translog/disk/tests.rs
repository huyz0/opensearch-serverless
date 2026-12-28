use super::*;

fn exercise(disk: &dyn TranslogDisk) {
    let f = disk.open("a", OpenMode::CreateNew).unwrap();
    assert!(disk.open("a", OpenMode::CreateNew).is_err());
    assert!(disk.open("b", OpenMode::Read).is_err());
    assert!(disk.open("b", OpenMode::Write).is_err());
    f.write_at(0, b"hello").unwrap();
    f.write_at(5, b" world").unwrap();
    f.write_at(0, b"J").unwrap();
    f.sync().unwrap();
    assert_eq!(f.len().unwrap(), 11);
    let mut buf = [0u8; 5];
    f.read_at(6, &mut buf).unwrap();
    assert_eq!(&buf, b"world");
    assert_eq!(
        f.read_at(7, &mut buf).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
    assert!(disk.exists("a").unwrap());
    disk.rename("a", "b").unwrap();
    assert!(!disk.exists("a").unwrap());
    let g = disk.open("b", OpenMode::Write).unwrap();
    assert_eq!(g.len().unwrap(), 11);
    let t = disk.open("b", OpenMode::Truncate).unwrap();
    assert!(t.is_empty().unwrap());
    disk.sync_dir().unwrap();
    assert!(disk.remove("b").unwrap());
    assert!(!disk.remove("b").unwrap());
}

#[test]
fn fs_and_mem_disks_behave_alike() {
    let tmp = oss_testkit::TempDir::new("stock-engine-disk");
    let fs = FsDisk::new(tmp.path()).unwrap();
    exercise(&fs);
    assert!(fs.open("../x", OpenMode::CreateNew).is_err());
    assert!(fs.exists("").is_err());
    exercise(&MemDisk::new());
}

#[test]
fn a_crash_keeps_what_was_synced_and_a_torn_one_half_the_rest() {
    let disk = MemDisk::new();
    let f = disk.open("a", OpenMode::CreateNew).unwrap();
    f.write_at(0, b"abcd").unwrap();
    f.sync().unwrap();
    disk.open("lost", OpenMode::CreateNew).unwrap();
    disk.sync_dir().unwrap();
    disk.remove("lost").unwrap();
    disk.open("new", OpenMode::CreateNew).unwrap();
    f.write_at(4, b"efgh").unwrap();
    disk.crash(true);
    assert_eq!(disk.names(), ["a", "lost"]);
    assert_eq!(disk.bytes("a").unwrap(), b"abcdef");
    f.write_at(0, b"X").unwrap();
    disk.crash(true);
    assert_eq!(disk.bytes("a").unwrap(), b"abcdef");
    disk.put("p", b"zz");
    disk.crash(false);
    assert_eq!(disk.bytes("p").unwrap(), b"zz");
    assert_eq!(disk.bytes("none"), None);
}

#[test]
fn a_crash_keeps_half_the_unsynced_tail_only_when_torn() {
    for (torn, extends, kept) in [(false, true, 4), (true, true, 6), (true, false, 4)] {
        let disk = MemDisk::new();
        let f = disk.open("f", OpenMode::CreateNew).unwrap();
        f.write_at(0, b"abcd").unwrap();
        f.sync().unwrap();
        disk.sync_dir().unwrap();
        if !extends {
            f.write_at(0, b"x").unwrap();
        }
        f.write_at(4, b"efgh").unwrap();
        disk.crash(torn);
        assert_eq!(
            disk.bytes("f").unwrap().len(),
            kept,
            "torn {torn} extends {extends}"
        );
    }
}

#[test]
fn the_file_system_disk_refuses_paths_and_reports_what_it_holds() {
    let tmp = oss_testkit::TempDir::new("stock-engine-disk");
    let disk = FsDisk::new(tmp.path()).unwrap();
    for bad in ["", "a/b", "a\\b", ".", ".."] {
        assert_eq!(
            disk.exists(bad).unwrap_err().kind(),
            io::ErrorKind::InvalidInput,
            "{bad:?}"
        );
    }
    let f = disk.open("f", OpenMode::CreateNew).unwrap();
    assert!(f.is_empty().unwrap());
    f.write_at(0, b"x").unwrap();
    assert!(!f.is_empty().unwrap());
    std::fs::create_dir(tmp.path().join("d")).unwrap();
    assert!(
        disk.remove("d").is_err(),
        "a directory is not a missing file"
    );
    assert!(!disk.remove("missing").unwrap());
}
