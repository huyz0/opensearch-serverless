//! The `egress` host operation over the notifications deliverer: a plugin's
//! POST goes out under the same address rules, bounds and slots as a
//! channel's, so one policy holds for everything the node sends.

use std::sync::Arc;

use oss_ext::egress::{EgressSink, Post};
use oss_ext::host::HostError;

use crate::notifications_route::Deliverer;

/// Posts for plugins through the node's deliverer.
pub struct NodeEgress {
    deliverer: Arc<Deliverer>,
}

impl NodeEgress {
    /// A sink posting through `deliverer`.
    #[must_use]
    pub fn new(deliverer: Arc<Deliverer>) -> Self {
        Self { deliverer }
    }
}

impl EgressSink for NodeEgress {
    fn post(&self, post: &Post) -> Result<u16, HostError> {
        let d = self
            .deliverer
            .post(&post.url, &post.headers, post.body.clone());
        // The deliverer's own refusals are words of a fixed set; any other
        // text is the target's status.
        match d.status_text.as_str() {
            "blocked" => Err(HostError::Denied),
            "rejected" => Err(HostError::Budget),
            "too large" => Err(HostError::TooLarge),
            "no url" => Err(HostError::Invalid),
            "timeout" | "refused" | "failed" => Err(HostError::Unavailable),
            _ => Ok(d.status_code),
        }
    }
}
