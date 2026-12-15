//! Verify continued availability when buffered response data leaves the worker.
use std::io;
pub(super) struct ServingWriter<'a, W> {
    pub(super) out: W,
    pub(super) check: &'a dyn Fn() -> bool,
}
impl<W: io::Write> io::Write for ServingWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if !(self.check)() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        self.out.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        if !(self.check)() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        self.out.flush()
    }
}

#[cfg(test)]
mod serving_tests {
    use super::*;
    use std::{cell::Cell, io::Write};
    #[test]
    fn expired_session_discards_buffered_output() {
        let live = Cell::new(true);
        let check = || live.get();
        let mut guarded = ServingWriter {
            out: Vec::new(),
            check: &check,
        };
        guarded.write_all(b"first").unwrap();
        live.set(false);
        assert!(guarded.write_all(b"second").is_err());
        assert!(guarded.flush().is_err());
        assert_eq!(guarded.out, b"first");
    }
}
