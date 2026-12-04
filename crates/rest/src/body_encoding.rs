//! Inflating a `gzip` or `deflate` request body, one chunk at a time.
//!
//! The compressed bytes arrive in the request's pooled body buffer; the
//! inflated bytes go to a second buffer of the same size. The inflater holds
//! only its window, a few header bytes and a running CRC.

use flate2::{Crc, Decompress, FlushDecompress, Status};

use crate::error::RestError;

/// A request body's `Content-Encoding`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Encoding {
    /// Sent as is.
    Identity,
    /// RFC 1952.
    Gzip,
    /// A zlib stream (RFC 1950), which is what HTTP's `deflate` means.
    Deflate,
}

impl Encoding {
    /// The coding a header value names; `None` for one this edge cannot
    /// read (`br`, a list of codings).
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let v = value.trim();
        if v.eq_ignore_ascii_case("gzip") || v.eq_ignore_ascii_case("x-gzip") {
            Some(Self::Gzip)
        } else if v.eq_ignore_ascii_case("deflate") {
            Some(Self::Deflate)
        } else if v.is_empty() || v.eq_ignore_ascii_case("identity") {
            Some(Self::Identity)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The fixed ten-byte gzip header.
    Head,
    /// The two length bytes of the extra field, then the field.
    ExtraLen,
    Extra(usize),
    /// A zero-terminated name or comment.
    Name,
    Comment,
    /// The two header-CRC bytes.
    HeadCrc(u8),
    /// The deflate stream.
    Data,
    /// The eight-byte gzip trailer.
    Trailer,
    /// Past the end of the stream.
    Done,
}

/// The state of one inflating body.
#[derive(Debug)]
pub(crate) struct Inflater {
    inflate: Decompress,
    gzip: bool,
    stage: Stage,
    flags: u8,
    fixed: [u8; 10],
    have: usize,
    extra_len: [u8; 2],
    trailer: [u8; 8],
    crc: Crc,
}

impl Inflater {
    pub(crate) fn new(encoding: Encoding) -> Self {
        let gzip = encoding == Encoding::Gzip;
        Self {
            inflate: Decompress::new(!gzip),
            gzip,
            stage: if gzip { Stage::Head } else { Stage::Data },
            flags: 0,
            fixed: [0; 10],
            have: 0,
            extra_len: [0; 2],
            trailer: [0; 8],
            crc: Crc::new(),
        }
    }

    /// Whether the stream has ended.
    pub(crate) fn finished(&self) -> bool {
        self.stage == Stage::Done
    }

    /// Takes compressed `input` (possibly none, to collect output held back
    /// when `out` was full) and writes inflated bytes to `out`; returns
    /// how many input bytes it used and how many output bytes it wrote.
    /// Input after the end of the stream is malformed.
    pub(crate) fn step(
        &mut self,
        input: &[u8],
        out: &mut [u8],
    ) -> Result<(usize, usize), RestError> {
        let mut used = 0usize;
        // The deflate stream may hold output past the end of its input when
        // `out` filled, so a stream in its data is stepped with no input too.
        while used < input.len() || (self.stage == Stage::Data && used == 0) {
            let rest = &input[used..];
            match self.stage {
                Stage::Done => return Err(bad("data after the end of the compressed body")),
                Stage::Data => {
                    let (n, w) = self.inflate_data(rest, out)?;
                    return Ok((used.saturating_add(n), w));
                }
                _ => used = used.saturating_add(self.header_or_trailer(rest)?),
            }
        }
        Ok((used, 0))
    }

    fn inflate_data(&mut self, input: &[u8], out: &mut [u8]) -> Result<(usize, usize), RestError> {
        let before_in = self.inflate.total_in();
        let before_out = self.inflate.total_out();
        let status = self
            .inflate
            .decompress(input, out, FlushDecompress::None)
            .map_err(|_| bad("the compressed body is corrupt"))?;
        let used = usize::try_from(self.inflate.total_in().saturating_sub(before_in)).unwrap_or(0);
        let wrote =
            usize::try_from(self.inflate.total_out().saturating_sub(before_out)).unwrap_or(0);
        if self.gzip {
            self.crc.update(&out[..wrote]);
        }
        if status == Status::StreamEnd {
            self.stage = if self.gzip {
                Stage::Trailer
            } else {
                Stage::Done
            };
            self.have = 0;
        }
        Ok((used, wrote))
    }

    /// Consumes header or trailer bytes from `input`; how many.
    fn header_or_trailer(&mut self, input: &[u8]) -> Result<usize, RestError> {
        match self.stage {
            Stage::Head => {
                let n = self.fill_fixed(input);
                if self.have == 10 {
                    if self.fixed[..3] != [0x1f, 0x8b, 8] {
                        return Err(bad("not a gzip body"));
                    }
                    self.flags = self.fixed[3];
                    self.stage = self.after(Stage::Head);
                }
                Ok(n)
            }
            Stage::ExtraLen => {
                let n = self.fill_two(input);
                if self.have == 2 {
                    let len = usize::from(u16::from_le_bytes(self.extra_len));
                    self.stage = if len == 0 {
                        self.after(Stage::Extra(0))
                    } else {
                        Stage::Extra(len)
                    };
                }
                Ok(n)
            }
            Stage::Extra(left) => {
                let n = left.min(input.len());
                let rest = left.saturating_sub(n);
                self.stage = if rest == 0 {
                    self.after(Stage::Extra(0))
                } else {
                    Stage::Extra(rest)
                };
                Ok(n)
            }
            Stage::Name | Stage::Comment => {
                let current = self.stage;
                match input.iter().position(|&b| b == 0) {
                    Some(i) => {
                        self.stage = self.after(current);
                        Ok(i.saturating_add(1))
                    }
                    None => Ok(input.len()),
                }
            }
            Stage::HeadCrc(seen) => {
                let n = usize::from(2u8.saturating_sub(seen)).min(input.len());
                let total = seen.saturating_add(u8::try_from(n).unwrap_or(2));
                self.stage = if total >= 2 {
                    Stage::Data
                } else {
                    Stage::HeadCrc(total)
                };
                Ok(n)
            }
            Stage::Trailer => {
                let take = 8usize.saturating_sub(self.have).min(input.len());
                self.trailer[self.have..self.have.saturating_add(take)]
                    .copy_from_slice(&input[..take]);
                self.have = self.have.saturating_add(take);
                if self.have == 8 {
                    self.check_trailer()?;
                    self.stage = Stage::Done;
                }
                Ok(take)
            }
            Stage::Data | Stage::Done => Ok(0),
        }
    }

    fn fill_fixed(&mut self, input: &[u8]) -> usize {
        let take = 10usize.saturating_sub(self.have).min(input.len());
        self.fixed[self.have..self.have.saturating_add(take)].copy_from_slice(&input[..take]);
        self.have = self.have.saturating_add(take);
        take
    }

    fn fill_two(&mut self, input: &[u8]) -> usize {
        let take = 2usize.saturating_sub(self.have).min(input.len());
        self.extra_len[self.have..self.have.saturating_add(take)].copy_from_slice(&input[..take]);
        self.have = self.have.saturating_add(take);
        take
    }

    /// The stage after `from`, in the header's fixed order, by `flags`.
    fn after(&mut self, from: Stage) -> Stage {
        self.have = 0;
        let order = |s: &Stage| match s {
            Stage::Head => 0,
            Stage::ExtraLen | Stage::Extra(_) => 1,
            Stage::Name => 2,
            Stage::Comment => 3,
            _ => 4,
        };
        let done = order(&from);
        if done < 1 && self.flags & 4 != 0 {
            return Stage::ExtraLen;
        }
        if done < 2 && self.flags & 8 != 0 {
            return Stage::Name;
        }
        if done < 3 && self.flags & 16 != 0 {
            return Stage::Comment;
        }
        if done < 4 && self.flags & 2 != 0 {
            return Stage::HeadCrc(0);
        }
        Stage::Data
    }

    fn check_trailer(&self) -> Result<(), RestError> {
        let want_crc = u32::from_le_bytes([
            self.trailer[0],
            self.trailer[1],
            self.trailer[2],
            self.trailer[3],
        ]);
        let want_len = u32::from_le_bytes([
            self.trailer[4],
            self.trailer[5],
            self.trailer[6],
            self.trailer[7],
        ]);
        let len = u32::try_from(self.inflate.total_out() & u64::from(u32::MAX)).unwrap_or(0);
        if self.crc.sum() != want_crc || len != want_len {
            return Err(bad("the gzip body's checksum or length does not match"));
        }
        Ok(())
    }
}

fn bad(reason: &'static str) -> RestError {
    RestError::illegal_argument(reason).closing()
}

#[cfg(test)]
#[path = "body_encoding_tests.rs"]
mod tests;
