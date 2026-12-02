//! A node that changed what its peers poll tells them: `ChangedRequest`.
//!
//! Rust nodes send this to each other only; the Java shell has no such
//! action, and a node that gets "no handler" for it loses nothing, because
//! the hint only hurries what the peer's next poll would read.

use crate::error::WireError;
use crate::stream::{Input, Output};

/// `internal:serverless/meta/changed`.
pub const CHANGED_ACTION: &str = "internal:serverless/meta/changed";

/// The longest topic a hint names, in bytes.
pub const MAX_TOPIC_BYTES: usize = 128;

/// The hint: which topic to read again. A topic is a name a component
/// registers, `core/…` for the node's own and `<plugin>/…` for a plugin's;
/// the wire carries only the name, so a new topic needs no new message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedRequest {
    /// The topic that changed.
    pub topic: String,
}

impl ChangedRequest {
    /// Writes the message.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for a topic past [`MAX_TOPIC_BYTES`].
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        if self.topic.len() > MAX_TOPIC_BYTES {
            return Err(WireError::too_large(
                "a change hint topic",
                MAX_TOPIC_BYTES,
                self.topic.len(),
            ));
        }
        out.string(&self.topic)
    }

    /// Reads the message.
    ///
    /// # Errors
    ///
    /// As the read it makes, or [`WireError::Malformed`] for an empty or
    /// over-long topic.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        let topic = input.string("a change hint")?;
        if topic.is_empty() || topic.len() > MAX_TOPIC_BYTES {
            return Err(WireError::malformed("a change hint", "topic length"));
        }
        Ok(Self { topic })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hint_round_trips_its_topic() {
        for topic in ["core/cluster-settings", "alerting/monitors"] {
            let request = ChangedRequest {
                topic: topic.to_owned(),
            };
            let mut bytes = Vec::new();
            request
                .write(&mut Output::new(&mut bytes, 256))
                .expect("write");
            assert_eq!(
                ChangedRequest::read(&mut Input::new(&bytes)).expect("read"),
                request
            );
        }
    }

    #[test]
    fn an_empty_over_long_or_truncated_hint_is_refused() {
        assert!(ChangedRequest::read(&mut Input::new(&[])).is_err());
        assert!(ChangedRequest::read(&mut Input::new(&[0])).is_err());
        assert!(ChangedRequest::read(&mut Input::new(&[5, b'a'])).is_err());
        let long = ChangedRequest {
            topic: "t".repeat(MAX_TOPIC_BYTES + 1),
        };
        assert!(long.write(&mut Output::new(&mut Vec::new(), 512)).is_err());
        let mut bytes = Vec::new();
        Output::new(&mut bytes, 512)
            .string(&"t".repeat(MAX_TOPIC_BYTES + 1))
            .expect("write");
        assert!(ChangedRequest::read(&mut Input::new(&bytes)).is_err());
    }
}
