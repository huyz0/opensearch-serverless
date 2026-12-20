//! The emulator's body handling: streaming a PUT into memory and selecting
//! a GET's bytes.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::chunk::ChunkSource;
use crate::error::{BlobError, BlobResult};
use crate::store::ByteRange;

/// Reads exactly `len` bytes of `body` through `buf` into a new allocation;
/// a body that ends early or runs past `len` is refused.
pub(super) fn stream(body: &mut dyn ChunkSource, buf: &mut [u8], len: u64) -> BlobResult<Vec<u8>> {
    let cap = usize::try_from(len).map_err(|_| BlobError::CapacityExceeded)?;
    // ALLOC: one object body, at most the emulator's capacity, reserved by the caller.
    let mut data = Vec::with_capacity(cap);
    while data.len() < cap {
        let n = body.fill(buf)?;
        if n == 0 {
            return Err(BlobError::InvalidArgument(
                "body shorter than its declared length",
            ));
        }
        if data.len().saturating_add(n) > cap {
            return Err(BlobError::InvalidArgument(
                "body longer than its declared length",
            ));
        }
        let chunk = buf
            .get(..n)
            .ok_or(BlobError::Stream("source filled past the buffer"))?;
        data.extend_from_slice(chunk);
    }
    if body.fill(buf)? != 0 {
        return Err(BlobError::InvalidArgument(
            "body longer than its declared length",
        ));
    }
    Ok(data)
}

/// The half-open byte span `range` selects in an object of `len` bytes.
pub(super) fn span(range: ByteRange, len: usize) -> BlobResult<(usize, usize)> {
    match range {
        ByteRange::Full => Ok((0, len)),
        ByteRange::From { start, len: want } => {
            let start = usize::try_from(start).map_err(|_| BlobError::InvalidRange)?;
            if start >= len {
                return Err(BlobError::InvalidRange);
            }
            let want = usize::try_from(want).unwrap_or(usize::MAX);
            Ok((start, start.saturating_add(want).min(len)))
        }
    }
}

/// The most bytes a second one GET's body streams at, as S3 serves one
/// stream at tens of MiB/s; 0 (the default) streams at memory speed.
#[derive(Debug, Default)]
pub(super) struct StreamRate(AtomicU64);

impl StreamRate {
    /// Sets the rate; 0 lifts it.
    pub(super) fn set(&self, bytes_per_second: u64) {
        self.0.store(bytes_per_second, Ordering::Relaxed);
    }

    /// Waits until `sent` bytes since `started` are within the rate.
    pub(super) fn wait(&self, started: Instant, sent: u64) {
        let rate = self.0.load(Ordering::Relaxed);
        if rate == 0 {
            return;
        }
        // Whole seconds and the rest apart, so no product overflows.
        let whole = sent.checked_div(rate).unwrap_or(0);
        let rest = sent.checked_rem(rate).unwrap_or(0);
        let due = Duration::from_secs(whole).saturating_add(Duration::from_nanos(
            rest.saturating_mul(1_000_000_000)
                .checked_div(rate)
                .unwrap_or(0),
        ));
        if let Some(early) = due.checked_sub(started.elapsed()) {
            std::thread::sleep(early);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_rate_holds_a_body_to_its_bytes_a_second() {
        let rate = StreamRate::default();
        let started = Instant::now();
        rate.wait(started, 1 << 30);
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "unset streams freely"
        );
        rate.set(1_000);
        rate.wait(started, 200);
        assert!(started.elapsed() >= Duration::from_millis(200));
    }
}
