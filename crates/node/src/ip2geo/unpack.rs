//! The file a datasource downloads is a zip with one CSV in it. It is spooled
//! to a private file as it is read (and checked, at its end, by the reader it
//! comes through), and its CSV is unpacked to a second private file, so the
//! CSV can be opened twice at once, to size its fields and to write the
//! table, without holding it in memory.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static SPOOLS: AtomicU64 = AtomicU64::new(0);

/// Why a downloaded file could not be turned into a CSV.
#[derive(Debug)]
pub enum UnpackError {
    /// The file could not be read to its end or written to the spool: the
    /// download failed, or its hash did not match.
    Io(io::Error),
    /// The file is not a zip with exactly one CSV in it.
    Archive(String),
}

impl std::fmt::Display for UnpackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Archive(why) => write!(f, "the file is not a datasource archive: {why}"),
        }
    }
}

impl std::error::Error for UnpackError {}

fn archive(why: &str) -> UnpackError {
    // ALLOC: error path; one message.
    UnpackError::Archive(why.to_owned())
}

/// A datasource's CSV in a private file, removed when this is dropped.
pub struct Spool {
    csv: PathBuf,
}

impl Spool {
    /// Spools `file`, a zip, to a file in `dir` and unpacks its one CSV to
    /// another; the zip is removed once it is unpacked.
    ///
    /// # Errors
    ///
    /// A read that fails (including the end of a file whose hash differs from
    /// its manifest's), a write that does, a file that is not a zip, with no
    /// CSV or more than one, or a CSV that unpacks to more than the bound.
    pub fn new(mut file: impl Read, dir: &Path, max_csv_bytes: u64) -> Result<Self, UnpackError> {
        let n = SPOOLS.fetch_add(1, Ordering::Relaxed);
        let stem = format!("ip2geo-{}-{n}", std::process::id());
        let zip_path = dir.join(format!("{stem}.zip"));
        let spool = Self {
            csv: dir.join(format!("{stem}.csv")),
        };
        let result = spool.unpack(&mut file, &zip_path, max_csv_bytes);
        let _ = fs::remove_file(&zip_path);
        // A failure leaves no CSV behind: `spool` drops here and removes it.
        result.map(|()| spool)
    }

    fn unpack(
        &self,
        file: &mut impl Read,
        zip_path: &Path,
        max_csv_bytes: u64,
    ) -> Result<(), UnpackError> {
        let out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(zip_path)
            .map_err(UnpackError::Io)?;
        let mut out = io::BufWriter::new(out);
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf).map_err(UnpackError::Io)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(UnpackError::Io)?;
        }
        out.flush().map_err(UnpackError::Io)?;
        drop(out);
        let mut zip = zip::ZipArchive::new(File::open(zip_path).map_err(UnpackError::Io)?)
            .map_err(|_| archive("it is not a readable zip"))?;
        let mut found = None;
        for i in 0..zip.len() {
            let entry = zip
                .by_index(i)
                .map_err(|_| archive("an entry is unreadable"))?;
            let is_csv = entry
                .name()
                .map(|n| n.to_ascii_lowercase().ends_with(".csv"))
                .unwrap_or(false);
            if !entry.is_dir() && is_csv {
                if found.is_some() {
                    return Err(archive("it holds more than one CSV"));
                }
                found = Some(i);
            }
        }
        let index = found.ok_or_else(|| archive("it holds no CSV"))?;
        let entry = zip
            .by_index(index)
            .map_err(|_| archive("the CSV is unreadable"))?;
        if entry.size() > max_csv_bytes {
            return Err(archive("the CSV unpacks to more than the allowed size"));
        }
        let mut csv = io::BufWriter::new(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&self.csv)
                .map_err(UnpackError::Io)?,
        );
        let size = entry.size();
        let copied = io::copy(&mut entry.take(size), &mut csv).map_err(UnpackError::Io)?;
        csv.flush().map_err(UnpackError::Io)?;
        if copied != size {
            return Err(archive("the CSV is shorter than its entry says"));
        }
        Ok(())
    }

    /// Opens the CSV from its start; each call is a reader of its own.
    ///
    /// # Errors
    ///
    /// The spool file cannot be opened.
    pub fn csv(&self) -> Result<BufReader<File>, UnpackError> {
        Ok(BufReader::new(
            File::open(&self.csv).map_err(UnpackError::Io)?,
        ))
    }

    /// Where the CSV is.
    pub fn path(&self) -> &Path {
        &self.csv
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.csv);
    }
}
