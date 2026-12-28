use std::cell::Cell;
use std::rc::Rc;

use oss_stock_cluster_state::SettingValue;
use oss_stock_cluster_state::custom::CustomRegistry;
use oss_stock_manager::disk::format::{MANIFEST, index_file};
use oss_stock_manager::{DiskPersistedState, Files, MemFiles, PersistError, PersistedState};

use crate::disk::{LIMIT, index, index_files, kept, open, with_indices};

#[test]
fn a_damaged_file_is_refused() {
    let mut disk = open(MemFiles::default()).expect("opened");
    let a = index("a", "ua", 1);
    disk.set_last_accepted(with_indices(1, std::slice::from_ref(&a)))
        .expect("first");
    let files = disk.into_files();

    for name in [MANIFEST.to_owned(), index_file(&a, 1)] {
        let mut bytes = files.read(&name, LIMIT).expect("read").expect("present");
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0x40;
        let mut damaged = files.clone();
        damaged.damage(&name, bytes.clone());
        assert!(open(damaged).is_err(), "a flipped bit in {name}");

        bytes.truncate(3);
        let mut torn = files.clone();
        torn.damage(&name, bytes);
        assert!(open(torn).is_err(), "a torn {name}");
    }

    // Another index's intact file under a's name.
    let b = index("b", "ub", 1);
    let mut swapped = files.clone();
    swapped.damage(
        &index_file(&a, 1),
        oss_stock_manager::disk::format::write_index(&b, LIMIT).expect("encoded"),
    );
    let error = open(swapped).err().expect("refused");
    assert!(error.message.contains("does not hold"), "{}", error.message);

    let mut missing = files.clone();
    missing.remove(&index_file(&a, 1)).expect("removed");
    let error = open(missing).err().expect("refused");
    assert!(error.message.contains("missing"), "{}", error.message);
}

#[test]
fn an_index_too_large_for_the_limit_is_refused_and_poisons() {
    let mut disk = DiskPersistedState::open(
        MemFiles::default(),
        CustomRegistry::empty(),
        1024,
        "opensearch",
        || "n".into(),
    )
    .expect("opened");
    let mut large = index("a", "ua", 1);
    large
        .settings
        .0
        .insert("index.big".into(), SettingValue::String("x".repeat(2048)));
    assert!(disk.set_last_accepted(with_indices(1, &[large])).is_err());
    assert!(disk.set_current_term(1).is_err(), "poisoned");
    assert_eq!(disk.current_term(), 0);
}

#[test]
fn a_file_over_the_limit_is_not_read() {
    let mut disk = open(MemFiles::default()).expect("opened");
    let mut large = index("a", "ua", 1);
    large
        .settings
        .0
        .insert("index.big".into(), SettingValue::String("x".repeat(4096)));
    disk.set_last_accepted(with_indices(1, &[large]))
        .expect("state");
    let error = DiskPersistedState::open(
        disk.into_files(),
        CustomRegistry::empty(),
        2048,
        "opensearch",
        || "n".into(),
    )
    .err()
    .expect("refused");
    assert!(error.message.contains("over 2060"), "{}", error.message);
}

#[test]
fn a_file_of_another_wire_version_is_refused() {
    let disk = open(MemFiles::default()).expect("opened");
    let mut files = disk.into_files();
    let mut bytes = files.read(MANIFEST, LIMIT).expect("read").expect("present");
    bytes[4..8].copy_from_slice(&3_090_099_u32.to_be_bytes());
    let end = bytes.len() - 4;
    let crc = crc32(&bytes[..end]);
    bytes[end..].copy_from_slice(&crc.to_be_bytes());
    files.damage(MANIFEST, bytes);
    let error = open(files).err().expect("refused");
    assert!(
        error.message.contains("was written at wire"),
        "{}",
        error.message
    );
}

/// CRC-32 (IEEE), bitwise: the checksum the files carry.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Files whose writes fail once `writes_left` reaches zero, and whose
/// removes fail while `fail_removes` is set.
#[derive(Default, Clone)]
struct Failing {
    files: MemFiles,
    writes_left: Rc<Cell<Option<u32>>>,
    fail_removes: Rc<Cell<bool>>,
}

impl Files for Failing {
    fn read(&self, name: &str, limit: usize) -> Result<Option<Vec<u8>>, PersistError> {
        self.files.read(name, limit)
    }

    fn write_durable(&mut self, name: &str, bytes: &[u8]) -> Result<(), PersistError> {
        match self.writes_left.get() {
            Some(0) => {
                return Err(PersistError {
                    message: "disk full".into(),
                });
            }
            Some(left) => self.writes_left.set(Some(left - 1)),
            None => {}
        }
        self.files.write_durable(name, bytes)
    }

    fn remove(&mut self, name: &str) -> Result<(), PersistError> {
        if self.fail_removes.get() {
            return Err(PersistError {
                message: "read-only".into(),
            });
        }
        self.files.remove(name)
    }

    fn list(&self) -> Result<Vec<String>, PersistError> {
        // LIST: files in memory, never the object store.
        self.files.list()
    }
}

fn open_failing(files: Failing) -> DiskPersistedState<Failing> {
    DiskPersistedState::open(files, CustomRegistry::empty(), LIMIT, "opensearch", || {
        "n".into()
    })
    .expect("opened")
}

#[test]
fn a_failed_write_keeps_the_old_values_and_poisons_until_reopened() {
    let failing = Failing::default();
    let writes_left = Rc::clone(&failing.writes_left);
    let mut disk = open_failing(failing);
    disk.set_current_term(1).expect("term");
    let accepted = with_indices(1, &[index("a", "ua", 1)]);
    disk.set_last_accepted(accepted.clone()).expect("state");

    writes_left.set(Some(0));
    let error = disk.set_current_term(2).expect_err("failed");
    assert_eq!(error.message, "writing manifest.st: disk full");
    assert_eq!(disk.current_term(), 1);
    writes_left.set(None);
    assert!(
        disk.set_current_term(2).is_err(),
        "poisoned after a failure"
    );
    assert_eq!(disk.last_accepted(), &accepted);

    let disk = open_failing(disk.into_files());
    assert_eq!(disk.current_term(), 1, "the failed term never reached disk");
}

#[test]
fn a_crash_between_an_index_file_and_the_manifest_leaves_the_old_state() {
    let failing = Failing::default();
    let writes_left = Rc::clone(&failing.writes_left);
    let mut disk = open_failing(failing);
    let accepted = with_indices(1, &[index("a", "ua", 1)]);
    disk.set_last_accepted(accepted.clone()).expect("state");

    // b's file lands, the manifest does not.
    writes_left.set(Some(1));
    let next = with_indices(2, &[index("a", "ua", 1), index("b", "ub", 1)]);
    assert!(disk.set_last_accepted(next).is_err());
    assert_eq!(disk.last_accepted(), &accepted);
    assert_eq!(index_files(&disk.files().files).len(), 2, "b's file landed");

    writes_left.set(None);
    let reopened = open_failing(disk.into_files());
    assert_eq!(reopened.last_accepted(), &kept(&accepted));
    assert_eq!(
        index_files(&reopened.files().files),
        vec![index_file(&index("a", "ua", 1), 1)],
        "the orphan is gone"
    );
}

#[test]
fn a_failed_cleanup_after_the_manifest_is_not_an_error() {
    let failing = Failing::default();
    let fail_removes = Rc::clone(&failing.fail_removes);
    let mut disk = open_failing(failing);
    let a = index("a", "ua", 1);
    disk.set_last_accepted(with_indices(1, &[a.clone(), index("b", "ub", 1)]))
        .expect("first");
    fail_removes.set(true);
    let next = with_indices(2, std::slice::from_ref(&a));
    disk.set_last_accepted(next.clone())
        .expect("accepted though b's file stays");
    assert_eq!(index_files(&disk.files().files).len(), 2);
    disk.set_current_term(2).expect("not poisoned");

    fail_removes.set(false);
    let reopened = open_failing(disk.into_files());
    assert_eq!(reopened.last_accepted(), &kept(&next));
    assert_eq!(
        index_files(&reopened.files().files),
        vec![index_file(&a, 1)]
    );
}
