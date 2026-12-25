//! One TLS session over one socket, read by the channel's reader thread and written by
//! whichever thread answers, at once. The session sits behind its own lock, never held during
//! socket I/O; the socket's write side sits behind the write lock, which spans sealing records
//! and writing them, so records leave in the order they were sealed. Records the read side
//! produces (a key update's answer, an alert) are sealed and written under the write lock too.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use oss_transport::secure::SecureRead;
use rustls::Connection;

/// The most TLS bytes read from the socket at once: one record and its header.
const RAW_BYTES: usize = 18 * 1024;
/// The most plaintext the session holds to send; every write drains it at once.
const SENDABLE_BYTES: usize = 64 * 1024;
// A TLS record carries at most 16 KiB of plaintext, plus its header and tag: one raw read
// holds a whole record, and one write's plaintext fills one.
const _: () = assert!(RAW_BYTES >= (16 << 10) + 256 + 5 && SENDABLE_BYTES >= 16 << 10);

/// The session and the socket's write side, shared by both halves.
pub(crate) struct Shared {
    tls: Mutex<Connection>,
    socket: Mutex<TcpStream>,
}

fn locked<T>(m: &Mutex<T>) -> io::Result<MutexGuard<'_, T>> {
    m.lock()
        .map_err(|_| io::Error::other("a thread failed while holding the TLS session"))
}

impl Shared {
    /// Seals whatever the session holds to send and writes it, under the write lock.
    #[cfg(test)]
    fn flush_records(&self, out: &mut Vec<u8>) -> io::Result<()> {
        self.flush_with(locked(&self.socket)?, out)
    }

    /// Seals whatever the session holds to send and writes it, for the read side: when a writer holds the write lock the
    /// records stay queued in the session, and that writer, or the next, seals them before
    /// its own (every write drains all the session holds), so the reader never waits on a
    /// writer stuck on a full socket.
    fn flush_if_free(&self, out: &mut Vec<u8>) -> io::Result<()> {
        match self.socket.try_lock() {
            Ok(socket) => self.flush_with(socket, out),
            Err(std::sync::TryLockError::WouldBlock) => Ok(()),
            Err(std::sync::TryLockError::Poisoned(_)) => Err(io::Error::other(
                "a thread failed while holding the TLS session",
            )),
        }
    }

    fn flush_with(
        &self,
        mut socket: MutexGuard<'_, TcpStream>,
        out: &mut Vec<u8>,
    ) -> io::Result<()> {
        out.clear();
        {
            let mut tls = locked(&self.tls)?;
            while tls.wants_write() {
                tls.write_tls(out)?;
            }
        }
        socket.write_all(out)
    }
}

/// Runs the handshake on `stream` until it is done, within `deadline`; the socket's own
/// timeouts are put back after.
pub(crate) fn handshake(
    tls: &mut Connection,
    stream: &TcpStream,
    deadline: Instant,
) -> io::Result<()> {
    let (read, write) = (stream.read_timeout()?, stream.write_timeout()?);
    let result = (|| {
        let mut io = stream;
        while tls.is_handshaking() {
            let left = deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or(io::ErrorKind::TimedOut)?;
            stream.set_read_timeout(Some(left))?;
            stream.set_write_timeout(Some(left))?;
            let (rd, wr) = tls.complete_io(&mut io)?;
            if rd == 0 && wr == 0 && tls.is_handshaking() {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
        }
        while tls.wants_write() {
            tls.write_tls(&mut io)?;
        }
        Ok(())
    })();
    stream.set_read_timeout(read)?;
    stream.set_write_timeout(write)?;
    result
}

/// Splits a session whose handshake is done into the channel's two halves.
pub(crate) fn halves(mut tls: Connection, stream: &TcpStream) -> io::Result<(TlsRead, TlsWrite)> {
    tls.set_buffer_limit(Some(SENDABLE_BYTES));
    let shared = Arc::new(Shared {
        tls: Mutex::new(tls),
        socket: Mutex::new(stream.try_clone()?),
    });
    let read = TlsRead {
        shared: Arc::clone(&shared),
        socket: stream.try_clone()?,
        // ALLOC: one record's bytes per channel, for the channel's life.
        raw: vec![0; RAW_BYTES].into_boxed_slice(),
        start: 0,
        end: 0,
        // ALLOC: the read side's records to send, grown to one record at most.
        out: Vec::new(),
    };
    let write = TlsWrite {
        shared,
        // ALLOC: one write's records, reused for the channel's life.
        out: Vec::with_capacity(RAW_BYTES),
    };
    Ok((read, write))
}

/// The read half.
pub(crate) struct TlsRead {
    shared: Arc<Shared>,
    socket: TcpStream,
    raw: Box<[u8]>,
    start: usize,
    end: usize,
    out: Vec<u8>,
}

impl Read for TlsRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let mut tls = locked(&self.shared.tls)?;
            match tls.reader().read(buf) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
            if self.start < self.end {
                let taken = tls.read_tls(&mut &self.raw[self.start..self.end])?;
                self.start = self.start.saturating_add(taken);
                let state = tls.process_new_packets();
                let send = tls.wants_write();
                drop(tls);
                if send {
                    self.shared.flush_if_free(&mut self.out)?;
                }
                state.map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                continue;
            }
            drop(tls);
            let n = self.socket.read(&mut self.raw)?;
            (self.start, self.end) = (0, n);
            if n == 0 {
                // The peer closed: the session says whether it closed cleanly.
                let mut tls = locked(&self.shared.tls)?;
                tls.read_tls(&mut &[][..])?;
                tls.process_new_packets()
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                // Past the end the session answers the end (0) after a close_notify, or
                // `UnexpectedEof` without one; it never waits.
                return tls.reader().read(buf);
            }
        }
    }
}

impl SecureRead for TlsRead {
    fn buffered(&self) -> bool {
        if self.start < self.end {
            return true;
        }
        let Ok(mut tls) = locked(&self.shared.tls) else {
            return true;
        };
        tls.process_new_packets()
            .map_or(true, |s| s.plaintext_bytes_to_read() > 0)
    }
}

/// The write half.
pub(crate) struct TlsWrite {
    shared: Arc<Shared>,
    out: Vec<u8>,
}

impl Write for TlsWrite {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut socket = locked(&self.shared.socket)?;
        self.out.clear();
        let n = {
            let mut tls = locked(&self.shared.tls)?;
            let n = tls.writer().write(buf)?;
            while tls.wants_write() {
                tls.write_tls(&mut self.out)?;
            }
            n
        };
        socket.write_all(&self.out)?;
        Ok(n)
    }

    /// Every write has already sealed and written its records, and a socket
    /// holds nothing to flush.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
impl TlsWrite {
    /// Asks the session for new traffic keys, sent before the next record.
    pub(crate) fn refresh_keys(&self) -> io::Result<()> {
        locked(&self.shared.tls)?
            .refresh_traffic_keys()
            .map_err(io::Error::other)
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
