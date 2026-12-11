//! A call as a span (docs/specs/request-tracing).

use super::{Answer, Call, CallError, Client, PeerId};
use crate::error::WireError;
use crate::stream::Output;
use oss_obs::span::{self, Kind};

impl Client {
    /// Sends `call` to `peer` with the message `write_message` writes (the
    /// whole request as its `writeTo` writes it, parent task id first), and
    /// waits for the answer. A sampled request records the call as a span.
    ///
    /// # Errors
    ///
    /// [`CallError`], telling the failures apart.
    pub fn call<F>(
        &self,
        peer: &PeerId,
        call: Call<'_>,
        write_message: F,
    ) -> Result<Answer, CallError>
    where
        F: FnOnce(&mut Output<'_>) -> Result<(), WireError>,
    {
        let mut span = span::child("transport.call", call.action, Kind::Client);
        let result = self.call_untraced(peer, call, write_message);
        if result.is_err() {
            span.failed();
        }
        result
    }
}
