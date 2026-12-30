//! The restore's pieces against an in-process store: where a ranged GET
//! starts and ends, how a stream is cut into files, and what is refused.

use lucene_store::{ByteBuffersDirectory, Directory};
use oss_blob::{BlobStore, Emulator, SliceSource};

use super::*;

fn store_with(key: &str, bytes: &[u8]) -> Emulator {
    let st = Emulator::new(1 << 20, 3);
    st.put(key, &mut SliceSource::new(bytes), &mut [0u8; 16])
        .expect("put");
    st
}

fn member(name: &str, offset: u64, length: Option<u64>) -> Member {
    Member {
        // ALLOC: test data, a few bytes.
        name: name.to_owned(),
        offset,
        length,
    }
}

fn file(dir: &ByteBuffersDirectory, name: &str) -> Vec<u8> {
    // ALLOC: test data, a few bytes.
    dir.open(name).expect("the file exists").to_vec()
}

fn pattern(n: u8) -> Vec<u8> {
    // ALLOC: test data, a few bytes.
    (0..n).collect()
}

#[test]
fn files_are_cut_from_a_stream_that_arrives_in_small_chunks_skipping_the_gaps() {
    let st = store_with("blob", &pattern(20));
    let dir = ByteBuffersDirectory::new();
    let members = [member("a", 2, Some(4)), member("b", 8, Some(4))];
    spread(&st, "blob", &members, &dir, &mut [0u8; 3]).expect("spread");
    assert_eq!(file(&dir, "a"), [2, 3, 4, 5]);
    assert_eq!(file(&dir, "b"), [8, 9, 10, 11]);
    assert_eq!(st.meter().count(oss_blob::S3Op::GetRange), 1);
    assert_eq!(st.meter().count(oss_blob::S3Op::Get), 0);
}

#[test]
fn files_of_no_bytes_are_created_without_a_request() {
    let st = store_with("blob", &pattern(4));
    let dir = ByteBuffersDirectory::new();
    let before = st.meter().total();
    let members = [member("a", 0, Some(0)), member("b", 0, Some(0))];
    spread(&st, "blob", &members, &dir, &mut [0u8; 8]).expect("spread");
    assert_eq!(st.meter().total(), before, "no GET for no bytes");
    assert!(file(&dir, "a").is_empty());
    assert!(file(&dir, "b").is_empty());
}

#[test]
fn a_blob_that_ends_inside_the_last_file_is_short_by_that_file() {
    let st = store_with("blob", &pattern(6));
    let dir = ByteBuffersDirectory::new();
    let members = [member("a", 0, Some(4)), member("b", 4, Some(6))];
    let err = spread(&st, "blob", &members, &dir, &mut [0u8; 8]).expect_err("short");
    assert!(matches!(&err, RestoreError::Short(n) if n == "b"), "{err}");
}

#[test]
fn a_blob_that_ends_before_a_file_starts_is_short_by_the_first_file() {
    let st = store_with("blob", &pattern(6));
    let dir = ByteBuffersDirectory::new();
    let members = [member("a", 100, Some(4))];
    let err = spread(&st, "blob", &members, &dir, &mut [0u8; 8]).expect_err("short");
    assert!(matches!(&err, RestoreError::Short(n) if n == "a"), "{err}");
}

#[test]
fn a_whole_blob_of_one_file_of_unknown_length_ends_with_the_stream() {
    let st = store_with("blob", &pattern(10));
    let dir = ByteBuffersDirectory::new();
    let members = [member("a", 0, None)];
    spread(&st, "blob", &members, &dir, &mut [0u8; 3]).expect("spread");
    assert_eq!(file(&dir, "a"), pattern(10));
    assert_eq!(st.meter().count(oss_blob::S3Op::Get), 1);
}

#[test]
fn a_known_length_last_file_the_stream_did_not_fill_is_not_finished() {
    let st = store_with("blob", &pattern(10));
    let dir = ByteBuffersDirectory::new();
    // The second file is last and has a length; the blob ends 2 bytes in.
    let members = [member("a", 0, Some(4)), member("b", 4, Some(8))];
    assert!(matches!(
        spread(&st, "blob", &members, &dir, &mut [0u8; 3]),
        Err(RestoreError::Short(n)) if n == "b"
    ));
}

#[test]
fn a_manifest_that_fits_the_first_buffer_is_read_in_one_request() {
    let st = std::sync::Arc::new(Emulator::new(1 << 20, 3));
    st.create_register("m", b"{}").expect("created");
    let registers = oss_blob::state::BlobState::new(st.clone());
    let before = st.meter().total();
    let (value, generation) = read_manifest(&registers, "m")
        .expect("read")
        .expect("there");
    assert_eq!(value, b"{}");
    assert!(generation > 0);
    assert_eq!(st.meter().total() - before, 1);
    assert!(read_manifest(&registers, "none").expect("read").is_none());
}

#[test]
fn every_restore_error_says_what_failed() {
    // ALLOC: test data, a few bytes.
    let text = |e: RestoreError| e.to_string();
    assert_eq!(
        // ALLOC: test data, a few bytes.
        text(RestoreError::Directory("full".to_owned())),
        "writing a restored file: full"
    );
    assert_eq!(
        // ALLOC: test data, a few bytes.
        text(RestoreError::Short("_0.cfs".to_owned())),
        "the blob of [_0.cfs] ends before the file does"
    );
    assert_eq!(text(RestoreError::TooLarge), "a manifest too large to read");
    assert_eq!(
        // ALLOC: test data, a few bytes.
        text(RestoreError::Unsized("_0.si".to_owned())),
        "[_0.si] has no length to read by runs"
    );
    assert!(text(RestoreError::Blob(BlobError::InvalidRange)).starts_with("reading the commit: "));
}

#[test]
fn reading_by_runs_never_asks_for_the_bytes_between_files() {
    let st = store_with("blob", &pattern(20));
    let dir = ByteBuffersDirectory::new();
    let members = [
        member("a", 2, Some(4)),
        member("b", 6, Some(2)),
        member("c", 12, Some(4)),
    ];
    spread_as(&st, "blob", &members, &dir, &mut [0u8; 3], Reads::Runs).expect("spread");
    assert_eq!(file(&dir, "a"), [2, 3, 4, 5]);
    assert_eq!(file(&dir, "b"), [6, 7]);
    assert_eq!(file(&dir, "c"), [12, 13, 14, 15]);
    // a and b touch: one read; c after a gap: another.
    assert_eq!(st.meter().count(oss_blob::S3Op::GetRange), 2);
    let spans = ByteBuffersDirectory::new();
    let before = st.meter().count(oss_blob::S3Op::GetRange);
    spread_as(&st, "blob", &members, &spans, &mut [0u8; 3], Reads::Spans).expect("spread");
    assert_eq!(
        Some(st.meter().count(oss_blob::S3Op::GetRange)),
        before.checked_add(1)
    );
}

#[test]
fn a_run_ends_only_where_a_file_starts_past_every_earlier_end() {
    let touching = [member("a", 0, Some(4)), member("b", 4, Some(4))];
    assert_eq!(run_len(&touching), 2);
    let nested = [
        member("a", 0, Some(10)),
        member("b", 2, Some(2)),
        member("c", 9, Some(4)),
    ];
    assert_eq!(run_len(&nested), 3);
    let gap = [member("a", 0, Some(4)), member("b", 5, Some(4))];
    assert_eq!(run_len(&gap), 1);
    let open = [member("a", 0, None), member("b", 100, Some(4))];
    assert_eq!(run_len(&open), 2);
    assert_eq!(run_len(&[]), 0);
}

#[test]
fn reading_by_runs_refuses_a_file_of_unknown_length_before_any_read() {
    let st = store_with("blob", &pattern(10));
    let dir = ByteBuffersDirectory::new();
    let before = st.meter().total();
    let members = [member("a", 0, Some(2)), member("b", 2, None)];
    let err =
        spread_as(&st, "blob", &members, &dir, &mut [0u8; 4], Reads::Runs).expect_err("unsized");
    assert!(
        matches!(&err, RestoreError::Unsized(n) if n == "b"),
        "{err}"
    );
    assert_eq!(st.meter().total(), before, "nothing read");
}

/// A memory directory that remembers the length of each file handed to it
/// whole.
#[derive(Default)]
struct Sizes {
    dir: ByteBuffersDirectory,
    // ALLOC: test data, one entry a file.
    sized: std::sync::Mutex<Vec<(String, u64)>>,
}

impl Directory for Sizes {
    fn list_all(&self) -> lucene_store::Result<Vec<String>> {
        self.dir.list_all()
    }
    fn open(&self, name: &str) -> lucene_store::Result<lucene_store::Input> {
        self.dir.open(name)
    }
    fn create_output(&self, name: &str) -> lucene_store::Result<FsIndexOutput> {
        self.dir.create_output(name)
    }
    fn keeps_files_in_memory(&self) -> bool {
        true
    }
    fn write_file(&self, name: &str, bytes: std::sync::Arc<[u8]>) -> lucene_store::Result<()> {
        if let Ok(mut sized) = self.sized.lock() {
            // ALLOC: test data, one name.
            sized.push((
                name.to_owned(),
                u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            ));
        }
        self.dir.write_file(name, bytes)
    }
    fn sync(&self, names: &[String]) -> lucene_store::Result<()> {
        self.dir.sync(names)
    }
    fn rename(&self, source: &str, dest: &str) -> lucene_store::Result<()> {
        self.dir.rename(source, dest)
    }
    fn delete_file(&self, name: &str) -> lucene_store::Result<()> {
        self.dir.delete_file(name)
    }
    fn sync_meta_data(&self) -> lucene_store::Result<()> {
        self.dir.sync_meta_data()
    }
    fn obtain_lock(&self, name: &str) -> lucene_store::Result<Box<dyn lucene_store::Lock>> {
        self.dir.obtain_lock(name)
    }
}

#[test]
fn a_file_of_known_length_is_created_at_that_length() {
    // A memory directory then holds each file once, not a grown buffer and
    // its copy.
    let st = store_with("blob", &pattern(20));
    let dir = Sizes::default();
    let members = [
        member("a", 0, Some(4)),
        member("huge", 4, Some(SIZED_MOST + 1)),
    ];
    // The huge file streams through an output, then is found short of its
    // length; the other is handed over whole.
    assert!(matches!(
        spread(&st, "blob", &members, &dir, &mut [0u8; 3]),
        Err(RestoreError::Short(_))
    ));
    // ALLOC: test data, one name.
    let expected = [("a".to_owned(), 4)];
    assert_eq!(*dir.sized.lock().expect("sizes"), expected);
    assert_eq!(file(&dir.dir, "a"), [0, 1, 2, 3]);
}

#[test]
fn a_whole_blob_read_cuts_files_from_the_blob_s_first_byte() {
    // A last file of unknown length makes the read a whole-blob GET, which
    // streams from byte 0 even when the first file starts later.
    let st = store_with("blob", &pattern(20));
    let dir = ByteBuffersDirectory::new();
    let members = [member("a", 2, Some(4)), member("b", 8, None)];
    spread(&st, "blob", &members, &dir, &mut [0u8; 3]).expect("spread");
    assert_eq!(file(&dir, "a"), [2, 3, 4, 5]);
    assert_eq!(file(&dir, "b"), pattern(20).get(8..).expect("tail"));
    assert_eq!(st.meter().count(oss_blob::S3Op::Get), 1);
}
