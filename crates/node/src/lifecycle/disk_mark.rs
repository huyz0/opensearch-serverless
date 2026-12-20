//! A node's claim on its local-copy disk: a small file of a random id
//! written once, read back by every readiness probe, so a disk deleted or
//! replaced under a running node turns it unready (docs/specs/ebs-disk-mark).

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// The mark's file name in the local-copy directory.
pub const FILE: &str = "disk-mark";

/// The longest mark read back: an id is 32 hex digits.
const MAX_BYTES: usize = 64;

/// What one read of a mark found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// The file holds the mark's id.
    Present,
    /// The file is missing, empty or holds another id: the disk is gone or
    /// another.
    Gone,
    /// The file could not be read; it may read again.
    Unreadable,
}

/// The id this process found or wrote in its local-copy directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskMark {
    path: PathBuf,
    id: String,
}

impl DiskMark {
    /// Reads the mark of `dir`, or writes a new one (synced, file and
    /// directory) when there is none.
    ///
    /// # Errors
    ///
    /// An I/O error creating the directory, or reading or writing the file.
    pub fn claim(dir: &Path) -> io::Result<Self> {
        let path = dir.join(FILE);
        if let Some(id) = read(&path)? {
            return Ok(Self { path, id });
        }
        std::fs::create_dir_all(dir)?;
        let id = new_id();
        let staged = dir.join(format!("{FILE}.tmp"));
        {
            let mut file = std::fs::File::create(&staged)?;
            file.write_all(id.as_bytes())?;
            file.sync_all()?;
        }
        std::fs::rename(&staged, &path)?;
        std::fs::File::open(dir)?.sync_all()?;
        Ok(Self { path, id })
    }

    /// What the file says now: this mark's id, gone (missing, empty or
    /// another id), or an error reading it, which may pass.
    #[must_use]
    pub fn check(&self) -> Check {
        match read(&self.path) {
            Ok(Some(id)) if id == self.id => Check::Present,
            Ok(_) => Check::Gone,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Check::Gone,
            Err(_) => Check::Unreadable,
        }
    }

    /// Whether the file still holds this mark's id.
    #[must_use]
    pub fn present(&self) -> bool {
        self.check() == Check::Present
    }

    /// The mark's id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// The trimmed contents of the mark at `path`, at most [`MAX_BYTES`];
/// `None` when the file is missing or empty.
fn read(path: &Path) -> io::Result<Option<String>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut buf = [0u8; MAX_BYTES];
    let mut len = 0;
    let mut reader = file.take(MAX_BYTES as u64);
    loop {
        let n = reader.read(&mut buf[len..])?;
        if n == 0 {
            break;
        }
        len = len.saturating_add(n);
    }
    let id = String::from_utf8_lossy(&buf[..len]);
    let id = id.trim();
    // ALLOC: at most MAX_BYTES, one probe's read.
    Ok((!id.is_empty()).then(|| id.to_owned()))
}

/// A 128-bit id in hex, unique in practice: two hashers of the standard
/// library's per-process random keys over the clock and the process id. It
/// only tells one disk from another, so it needs no cryptographic source.
fn new_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let half = |salt: u8| {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(nanos);
        h.write_u32(std::process::id());
        h.write_u8(salt);
        h.finish()
    };
    format!("{:016x}{:016x}", half(0), half(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oss-disk-mark-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_claim_writes_a_mark_once_and_reads_it_back_after() {
        let dir = scratch("claim");
        let first = DiskMark::claim(&dir).expect("claims");
        assert_eq!(first.id().len(), 32);
        assert!(dir.join(FILE).is_file());
        assert!(!dir.join(format!("{FILE}.tmp")).exists());
        let again = DiskMark::claim(&dir).expect("claims again");
        assert_eq!(again, first, "the same disk keeps its id across restarts");
        std::fs::remove_dir_all(&dir).expect("cleans");
    }

    #[test]
    fn a_mark_is_lost_once_its_disk_is_gone_or_another() {
        let dir = scratch("lost");
        let mark = DiskMark::claim(&dir).expect("claims");
        assert!(mark.present());
        std::fs::remove_dir_all(&dir).expect("removes");
        assert!(!mark.present(), "directory gone");
        std::fs::create_dir_all(&dir).expect("recreates");
        assert!(!mark.present(), "directory recreated empty");
        std::fs::write(dir.join(FILE), "another").expect("writes");
        assert!(!mark.present(), "another disk's mark");
        std::fs::write(dir.join(FILE), format!("{}\n", mark.id())).expect("writes");
        assert!(mark.present(), "its own id again");
        std::fs::remove_file(dir.join(FILE)).expect("removes");
        assert_eq!(mark.check(), Check::Gone, "file gone");
        std::fs::create_dir(dir.join(FILE)).expect("a directory in its place");
        assert_eq!(mark.check(), Check::Unreadable, "a read that fails");
        std::fs::remove_dir_all(&dir).expect("cleans");
    }
}
