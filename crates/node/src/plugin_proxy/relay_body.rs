//! A request body as the reader a relay sends from: refusing a body past
//! its limit, and passing it through a [`Gate`] when the caller gives one.

use std::io::{self, Read};

/// What a relayed body passes through on its way out: it gives out only
/// the bytes it has checked, and refuses the body by failing.
pub(crate) trait Gate {
    /// Takes `chunk`, the next bytes of the body, and appends to `out` the
    /// bytes that may be sent now.
    ///
    /// # Errors
    ///
    /// The body is refused: nothing more is sent.
    fn pass(&mut self, chunk: &[u8], out: &mut Vec<u8>) -> Result<(), String>;

    /// The body ended: appends to `out` what was held back.
    ///
    /// # Errors
    ///
    /// The body is refused: its last bytes are never sent.
    fn finish(&mut self, out: &mut Vec<u8>) -> Result<(), String>;
}

/// A request body as a reader, refusing a body past its limit.
pub(super) struct BodyReader<'b, 'a, 'g> {
    body: &'b mut oss_rest::Body<'a>,
    left: u64,
    over: bool,
    /// What the caller's buffer has had no room for yet.
    carry: Vec<u8>,
    gate: Option<&'g mut dyn Gate>,
    /// Whether the body's end went through the gate.
    ended: bool,
}

impl<'b, 'a, 'g> BodyReader<'b, 'a, 'g> {
    /// A reader of `body`, at most `left` bytes of it, `carry` first.
    pub(super) fn new(
        body: &'b mut oss_rest::Body<'a>,
        left: u64,
        carry: Vec<u8>,
        gate: Option<&'g mut dyn Gate>,
    ) -> Self {
        Self {
            body,
            left,
            over: false,
            carry,
            gate,
            ended: false,
        }
    }

    /// Whether the body went past its limit.
    pub(super) fn over(&self) -> bool {
        self.over
    }

    /// Reads chunks until there is something to give out, or the end.
    fn fill(&mut self) -> io::Result<()> {
        while self.carry.is_empty() && !self.ended {
            let chunk = self
                .body
                .next_chunk()
                .map_err(|e| io::Error::other(format!("{e:?}")))?;
            let Some(chunk) = chunk else {
                self.ended = true;
                if let Some(gate) = self.gate.as_mut() {
                    gate.finish(&mut self.carry).map_err(io::Error::other)?;
                }
                return Ok(());
            };
            let len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
            if len > self.left {
                self.over = true;
                return Err(io::Error::other("the request body is over the limit"));
            }
            self.left = self.left.saturating_sub(len);
            match self.gate.as_mut() {
                Some(gate) => gate
                    .pass(chunk, &mut self.carry)
                    .map_err(io::Error::other)?,
                // ALLOC: at most one body chunk, the body buffer's size.
                None => self.carry.extend_from_slice(chunk),
            }
        }
        Ok(())
    }
}

impl Read for BodyReader<'_, '_, '_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.fill()?;
        let n = self.carry.len().min(out.len());
        out[..n].copy_from_slice(&self.carry[..n]);
        self.carry.drain(..n);
        Ok(n)
    }
}
