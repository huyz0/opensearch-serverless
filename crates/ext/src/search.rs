//! The seam a plugin searches through: `search`, one call that runs a search
//! over the node's own indexes and answers the response body
//! (docs/specs/plugin-system, Host API 1.0).
//!
//! The call's bytes are those of `job.submit`: an index expression and a
//! search body. [`SearchSink`] is the node's side, [`SearchBackend`] serves
//! the operation from it and hands every other operation to the backend
//! behind it.

use std::sync::Arc;

use crate::host::{Backend, HostError, Who};
use crate::job::decode_submit;

/// The most bytes of a search's response.
pub use crate::job::MAX_RESULT_BYTES;

/// The node's side of `search`.
pub trait SearchSink: Send + Sync {
    /// Runs `body` over the indexes `index` names, answering the response.
    ///
    /// # Errors
    ///
    /// Why the search was refused or failed; a response over
    /// [`MAX_RESULT_BYTES`] is `TooLarge`.
    fn search(&self, who: &Who<'_>, index: &str, body: &[u8]) -> Result<Vec<u8>, HostError>;
}

/// Serves `search` from a [`SearchSink`] and every other operation from
/// `rest`.
pub struct SearchBackend {
    sink: Arc<dyn SearchSink>,
    rest: Arc<dyn Backend>,
}

impl SearchBackend {
    /// A backend searching through `sink`, deferring the rest to `rest`.
    pub fn new(sink: Arc<dyn SearchSink>, rest: Arc<dyn Backend>) -> Self {
        Self { sink, rest }
    }
}

impl Backend for SearchBackend {
    fn supports(&self, capability: &crate::Capability) -> bool {
        matches!(capability, crate::Capability::Search) || self.rest.supports(capability)
    }

    fn call(&self, who: &Who<'_>, op: &str, input: &[u8]) -> Result<Vec<u8>, HostError> {
        if op != "search" {
            return self.rest.call(who, op, input);
        }
        let (index, body) = decode_submit(input).map_err(|_| HostError::Invalid)?;
        let out = self.sink.search(who, &index, &body)?;
        if out.len() > MAX_RESULT_BYTES {
            return Err(HostError::TooLarge);
        }
        Ok(out)
    }
}
