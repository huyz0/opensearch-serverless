//! A register buffer that starts small and grows only when a record does
//! not fit, so a caller reserves memory for the records it meets rather
//! than for the largest one a register may hold (ADR 0004).

use crate::MetaError;

/// Asked for `bytes` more before a buffer grows by that much: the caller
/// reserves them, or refuses with the error the call then returns.
pub type Grow<'a> = &'a (dyn Fn(usize) -> Result<(), MetaError> + Sync);

/// How much larger each growth makes a buffer: 64 KiB, 1 MiB, 16 MiB.
const GROWTH: usize = 16;

/// A buffer of `bytes`, growing toward `max` through `grow`.
pub struct GrowBuf<'a> {
    buf: Vec<u8>,
    max: usize,
    grow: Option<Grow<'a>>,
}

impl<'a> GrowBuf<'a> {
    /// A buffer of `bytes` that never grows.
    #[must_use]
    pub fn fixed(bytes: usize) -> Self {
        Self {
            // ALLOC: one register buffer, `bytes`, reserved by the caller.
            buf: vec![0; bytes],
            max: bytes,
            grow: None,
        }
    }

    /// A buffer of `first` bytes (at most `max`) that grows sixteenfold, up
    /// to `max`, each time a record does not fit, asking `grow` first.
    #[must_use]
    pub fn growing(first: usize, max: usize, grow: Grow<'a>) -> Self {
        Self {
            // ALLOC: one register buffer, `first`, reserved by the caller.
            buf: vec![0; first.min(max)],
            max,
            grow: Some(grow),
        }
    }

    /// Its length now.
    #[must_use]
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// Whether it holds no bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// The bytes, to read or write a record through.
    pub fn bytes(&mut self) -> &mut [u8] {
        &mut self.buf
    }

    /// Grows after `e`, when `e` says a record did not fit and the buffer
    /// may grow: whether it grew, so the step that failed may run again.
    ///
    /// # Errors
    ///
    /// What the grow callback refused with.
    pub fn grow_after(&mut self, e: &MetaError) -> Result<bool, MetaError> {
        let Some(grow) = self.grow else {
            return Ok(false);
        };
        let len = self.buf.len();
        if !e.is_short_buffer() || len >= self.max {
            return Ok(false);
        }
        let next = len.max(1).saturating_mul(GROWTH).min(self.max);
        grow(next.saturating_sub(len))?;
        // ALLOC: the growth just reserved through `grow`.
        self.buf.resize(next, 0);
        Ok(true)
    }

    /// `step` through the buffer, run again after each growth while what it
    /// reads or writes does not fit. `step` must send nothing before it
    /// fails for a short buffer, as every read, and every write that encodes
    /// its record first, does; its result is owned, never borrowed from
    /// the buffer.
    ///
    /// # Errors
    ///
    /// What `step` failed with last, or what the grow callback refused with.
    pub fn run<T>(
        &mut self,
        mut step: impl FnMut(&mut [u8]) -> Result<T, MetaError>,
    ) -> Result<T, MetaError> {
        loop {
            match step(&mut self.buf) {
                Err(e) if self.grow_after(&e)? => {}
                done => return done,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use oss_blob::BlobError;
    use oss_format::FormatError;

    use super::*;

    fn short() -> MetaError {
        MetaError::Blob(BlobError::InvalidArgument(oss_blob::register::SHORT_BUFFER))
    }

    #[test]
    fn a_record_that_does_not_fit_grows_the_buffer_sixteenfold_up_to_the_ceiling() {
        let asked = Mutex::new(Vec::new());
        let grow = |n: usize| {
            asked.lock().expect("held").push(n);
            Ok(())
        };
        let mut buf = GrowBuf::growing(4, 100, &grow);
        let need = 70;
        let got = buf.run(|b| {
            if b.len() < need {
                Err(short())
            } else {
                Ok(b.len())
            }
        });
        assert_eq!(got.expect("fits"), 100);
        assert_eq!(*asked.lock().expect("held"), vec![60, 36]);
        // A record longer than the ceiling stays refused, with no growth.
        let refused = buf.run(|_| Err::<(), _>(short())).expect_err("too long");
        assert!(refused.is_short_buffer());
        assert_eq!(asked.lock().expect("held").len(), 2);
    }

    #[test]
    fn only_a_short_buffer_grows_and_a_refused_growth_is_the_answer() {
        let grow = |_: usize| Err(MetaError::Contended);
        let mut buf = GrowBuf::growing(4, 64, &grow);
        let other = buf
            .run(|_| Err::<(), _>(MetaError::Blob(BlobError::Unavailable)))
            .expect_err("store down");
        assert!(matches!(other, MetaError::Blob(BlobError::Unavailable)));
        let refused = buf.run(|_| Err::<(), _>(short())).expect_err("no room");
        assert!(matches!(refused, MetaError::Contended));
        assert_eq!(buf.len(), 4);
        let encoded = MetaError::Format(FormatError::TooLarge {
            what: "record",
            limit: 4,
            actual: 9,
        });
        assert!(!GrowBuf::fixed(4).grow_after(&encoded).expect("fixed"));
    }
}
