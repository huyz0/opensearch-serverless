//! A restored file of known length held once: in a directory that keeps its
//! files in memory, one zeroed allocation of the file's length, filled in
//! place and handed over whole ([`Directory::write_file`]), never a grown
//! buffer and a copy on close. Any other directory streams it through an
//! output.

use std::sync::Arc;

use lucene_store::{DataOutput, Directory, FsIndexOutput};

use super::SIZED_MOST;

/// A file of known length, filled in place and handed to its directory
/// whole by [`WholeFile::publish`].
pub(super) struct WholeFile {
    name: String,
    bytes: Arc<[u8]>,
}

impl WholeFile {
    /// The file `name` of `len` zero bytes, when `dir` keeps files in memory
    /// and `len` is at most [`SIZED_MOST`]; `None` otherwise (stream it).
    pub(super) fn create(
        dir: &dyn Directory,
        name: &str,
        len: u64,
    ) -> lucene_store::Result<Option<Self>> {
        if len > SIZED_MOST || !dir.keeps_files_in_memory() {
            return Ok(None);
        }
        Ok(Some(Self {
            // ALLOC: one name a restored file.
            name: name.to_owned(),
            // ALLOC: the file's length, at most SIZED_MOST, inside the commit
            // bytes the open reserved.
            bytes: lucene_store::zeroed_bytes(len)?,
        }))
    }

    /// The file's name and its bytes, to be written in place in any order,
    /// or `None` if the allocation were shared, which it never is before it
    /// is published: a caller fails rather than publish bytes it could not
    /// write.
    pub(super) fn name_and_bytes_mut(&mut self) -> Option<(&str, &mut [u8])> {
        Arc::get_mut(&mut self.bytes).map(|bytes| (self.name.as_str(), bytes))
    }

    /// The file's length.
    pub(super) fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Hands the file to `dir`, readable with its bytes as they are.
    pub(super) fn publish(self, dir: &dyn Directory) -> lucene_store::Result<()> {
        dir.write_file(&self.name, self.bytes)
    }
}

/// A restored file being written in order.
pub(super) enum Out {
    /// Through the directory's output.
    Stream(FsIndexOutput),
    /// In place, up to `at`.
    Whole { file: WholeFile, at: usize },
}

impl Out {
    /// The output for `name`: whole when its length is known and `dir` keeps
    /// files in memory.
    pub(super) fn create(
        dir: &dyn Directory,
        name: &str,
        len: Option<u64>,
    ) -> lucene_store::Result<Self> {
        if let Some(len) = len
            && let Some(file) = WholeFile::create(dir, name, len)?
        {
            return Ok(Out::Whole { file, at: 0 });
        }
        dir.create_output(name).map(Out::Stream)
    }

    /// Appends `b`; refuses bytes past a whole file's length.
    pub(super) fn write(&mut self, b: &[u8]) -> Result<(), &'static str> {
        match self {
            Out::Stream(out) => {
                out.write_bytes(b);
                Ok(())
            }
            Out::Whole { file, at } => {
                let start = *at;
                let end = start.checked_add(b.len()).ok_or("a file past its length")?;
                let (_, bytes) = file
                    .name_and_bytes_mut()
                    .ok_or("a file shared before it is full")?;
                bytes
                    .get_mut(start..end)
                    .ok_or("a file past its length")?
                    .copy_from_slice(b);
                *at = end;
                Ok(())
            }
        }
    }

    /// Ends the file: a whole one must hold every byte of its length.
    pub(super) fn close(self, dir: &dyn Directory) -> Result<(), String> {
        match self {
            // ALLOC: error path; one message.
            Out::Stream(out) => out.close().map(|_| ()).map_err(|e| e.to_string()),
            Out::Whole { file, at } => {
                if at != file.len() {
                    // ALLOC: error path; one message.
                    return Err(format!(
                        "{}: {at} of {} bytes written",
                        file.name,
                        file.len()
                    ));
                }
                // ALLOC: error path; one message.
                file.publish(dir).map_err(|e| e.to_string())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use lucene_store::{ByteBuffersDirectory, Directory, FsDirectory};

    use super::Out;

    #[test]
    fn a_memory_directory_gets_the_file_whole_and_only_when_full() {
        let dir = ByteBuffersDirectory::new();
        let mut out = Out::create(&dir, "a", Some(4)).expect("created");
        assert!(matches!(out, Out::Whole { .. }));
        out.write(b"ab").expect("fits");
        assert!(out.write(b"cde").is_err(), "past the length");
        out.write(b"cd").expect("fits");
        out.close(&dir).expect("full");
        assert_eq!(&*dir.open("a").expect("readable"), b"abcd");

        let mut short = Out::create(&dir, "b", Some(3)).expect("created");
        short.write(b"x").expect("fits");
        assert!(short.close(&dir).is_err(), "short of its length");
        assert!(dir.open("b").is_err(), "nothing published");

        let unknown = Out::create(&dir, "c", None).expect("created");
        assert!(matches!(unknown, Out::Stream(_)), "no length: streamed");
    }

    #[test]
    fn a_directory_on_disk_streams_the_file() {
        let tmp = std::env::temp_dir().join(format!("oss-restore-whole-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let dir = FsDirectory::open(&tmp);
        let mut out = Out::create(&dir, "a", Some(2)).expect("created");
        assert!(matches!(out, Out::Stream(_)));
        out.write(b"hi").expect("written");
        out.close(&dir).expect("closed");
        assert_eq!(dir.file_length("a").expect("length"), 2);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
