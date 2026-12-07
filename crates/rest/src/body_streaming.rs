//! Preserve transport boundaries across bounded reads and batch deadlines.

use std::time::Instant;

use super::{Body, Chunk, Framing, malformed};
use crate::RestError;

/// A streaming read may complete a transport piece, reach a batch deadline
/// or finish the request.
#[derive(Debug, PartialEq, Eq)]
pub enum TransportPiece<'a> {
    /// One buffer of data and whether it ends the transport piece.
    Data(&'a [u8], bool),
    /// The optional batch deadline arrived while the upload was open.
    BatchElapsed,
    /// The upload has ended, including any trailers.
    End,
}

impl Body<'_> {
    /// Reads up to one buffer of a transport piece. The final part is
    /// returned after its framing has been validated. A fixed-length request
    /// has one piece. The optional deadline limits a live socket read and
    /// preserves the unread part of the request for a later call.
    ///
    /// # Errors
    ///
    /// The framing or read failed, or a content decoder obscures the
    /// transport boundaries.
    pub fn next_transport_piece(
        &mut self,
        deadline: Option<Instant>,
    ) -> Result<TransportPiece<'_>, RestError> {
        if self.inflate.is_some() {
            return Err(RestError::illegal_argument(
                "content encoding is not supported for transport pieces",
            ));
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(TransportPiece::BatchElapsed);
        }
        self.src.set_batch_deadline(deadline);
        let got = self.read_transport_piece();
        let elapsed = self.src.batch_elapsed();
        self.src.set_batch_deadline(None);
        if elapsed && got.is_err() {
            return Ok(TransportPiece::BatchElapsed);
        }
        Ok(match got? {
            None => TransportPiece::End,
            Some((read, last)) => TransportPiece::Data(self.filled(read), last),
        })
    }

    fn read_transport_piece(&mut self) -> Result<Option<(usize, bool)>, RestError> {
        let read = if let Some(tail) = self.transport_tail {
            tail
        } else {
            let Some(read) = self.next_raw()? else {
                return Ok(None);
            };
            read
        };
        let end = match self.framing {
            Framing::Chunked(Chunk::DataEnd) => {
                // The buffer still holds this piece's last bytes if its
                // ending has not arrived by the batch deadline.
                self.transport_tail = Some(read);
                if self.line(2)? != 0 {
                    return Err(malformed("chunk data is not followed by a line ending"));
                }
                self.consume_line();
                self.framing = Framing::Chunked(Chunk::Size);
                self.transport_tail = None;
                true
            }
            Framing::Length(0) => true,
            _ => false,
        };
        Ok(Some((read, end)))
    }
}
