//! Inflating a coded request body inside [`Body`]: the compressed chunk sits in
//! the body buffer, the inflated one in a second buffer reserved from the
//! request-body pool.

use oss_mem::{Pool, Reservation};

use super::{BREAKER_LABEL, Body, as_u64, malformed};
use crate::body_encoding::{Encoding, Inflater};
use crate::error::RestError;

/// What the inflater itself holds: its 32 KiB window and decoding tables, rounded up.
const INFLATER_STATE: usize = 64 << 10;

/// A coded body's inflating state: the output buffer and what of the
/// compressed chunk in the body buffer is still to be read.
pub(super) struct Inflate {
    pub(super) inflater: Inflater,
    pub(super) out: Vec<u8>,
    pub(super) hold: Option<Reservation>,
    pub(super) pos: usize,
    pub(super) len: usize,
    pub(super) produced: u64,
    /// The last step filled the output buffer, so more may be held back.
    pub(super) full: bool,
}

impl<'a> Body<'a> {
    /// Reads the body as `encoding` says: a gzip or deflate body is inflated
    /// into chunks, bounded by `http.max_content_length` once inflated.
    #[must_use]
    pub(crate) fn with_encoding(mut self, encoding: Encoding) -> Self {
        if encoding != Encoding::Identity {
            self.inflate = Some(Inflate {
                inflater: Inflater::new(encoding),
                // ALLOC: empty until the first chunk reserves its buffer.
                out: Vec::new(),
                hold: None,
                pos: 0,
                len: 0,
                produced: 0,
                full: false,
            });
        }
        self
    }

    /// The next inflated chunk; see [`Self::inflate_step`].
    pub(super) fn next_inflated(&mut self) -> Result<Option<&[u8]>, RestError> {
        let wrote = self.inflate_step()?;
        Ok(match (wrote, &self.inflate) {
            (Some(n), Some(i)) => Some(&i.out[..n]),
            _ => None,
        })
    }

    /// Produces the next inflated chunk into the output buffer and returns
    /// its length, or `None` at the end. Compressed bytes come off the wire
    /// into the body buffer; the output buffer is reserved from the
    /// request-body pool on first use.
    fn inflate_step(&mut self) -> Result<Option<usize>, RestError> {
        let size = self.max_chunk();
        if self.inflate.as_ref().is_some_and(|i| i.hold.is_none()) {
            let hold = self
                .budget
                .try_reserve(Pool::RequestBodies, size.saturating_add(INFLATER_STATE))
                .map_err(|e| RestError::circuit_breaking(&e, BREAKER_LABEL))?;
            if let Some(i) = &mut self.inflate {
                i.hold = Some(hold);
                // ALLOC: one body buffer's size, reserved above.
                i.out = vec![0; size];
            }
        }
        loop {
            let raw_left = self
                .inflate
                .as_ref()
                .is_some_and(|i| i.pos < i.len || i.full);
            if !raw_left {
                let Some(n) = self.next_raw()? else {
                    let finished = self.inflate.as_ref().is_some_and(|i| i.inflater.finished());
                    return if finished {
                        Ok(None)
                    } else {
                        Err(malformed("the compressed body ends before its stream does"))
                    };
                };
                if let Some(i) = &mut self.inflate {
                    i.pos = 0;
                    i.len = n;
                }
            }
            let (Some(i), Some(buf)) = (&mut self.inflate, &mut self.buffer) else {
                return Ok(None);
            };
            let input = &buf.bytes()[i.pos..i.len];
            let (used, wrote) = i.inflater.step(input, &mut i.out)?;
            i.pos = i.pos.saturating_add(used);
            i.produced = i.produced.saturating_add(as_u64(wrote));
            i.full = wrote == i.out.len();
            if i.produced > self.max {
                return Err(RestError::too_large());
            }
            if wrote > 0 {
                return Ok(Some(wrote));
            }
        }
    }
}
