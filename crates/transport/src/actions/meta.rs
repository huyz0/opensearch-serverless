//! A node that changed what its peers poll tells them: `ChangedRequest`.
//!
//! Rust nodes send this to each other only; the Java shell has no such
//! action, and a node that gets "no handler" for it loses nothing, because
//! the hint only hurries what the peer's next poll would read.
//!
//! A hint carries an id and a hop budget so a peer can pass it on: a peer
//! that has not seen the id reads, then tells a few peers of its own with one
//! hop less. A message from an older node has neither, and is read as a hint
//! that is neither deduplicated nor passed on.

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
    /// Names this announcement, chosen by the node that made it; `0` when the
    /// sender did not name it, which is never deduplicated or passed on.
    pub id: u64,
    /// How many more peers-of-peers it may be passed on to.
    pub ttl: u8,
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
        out.string(&self.topic)?;
        out.long(i64::from_ne_bytes(self.id.to_ne_bytes()))?;
        out.byte(self.ttl)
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
        if input.remaining() == 0 {
            return Ok(Self {
                topic,
                id: 0,
                ttl: 0,
            });
        }
        let id = u64::from_ne_bytes(input.long("a change hint id")?.to_ne_bytes());
        let ttl = input.byte("a change hint ttl")?;
        Ok(Self { topic, id, ttl })
    }
}

/// `internal:serverless/meta/digest`.
pub const DIGEST_ACTION: &str = "internal:serverless/meta/digest";

/// The most (topic, generation) pairs a digest holds: one a topic a node can
/// hold.
pub const MAX_DIGEST: usize = 64;

/// What a node has applied of each topic that has a generation, sent to a
/// peer and answered with the peer's own, so the one that is behind reads.
/// A generation only grows for one topic, so a node that sees a peer's above
/// its own knows a change landed that it has not read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Digest {
    /// A topic and the generation this node has applied of it.
    pub entries: Vec<(String, u64)>,
}

impl Digest {
    /// Writes the message.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past [`MAX_DIGEST`] entries or for a topic past
    /// [`MAX_TOPIC_BYTES`].
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        if self.entries.len() > MAX_DIGEST {
            return Err(WireError::too_large(
                "a digest",
                MAX_DIGEST,
                self.entries.len(),
            ));
        }
        out.vint(i32::try_from(self.entries.len()).unwrap_or(0))?;
        for (topic, generation) in &self.entries {
            if topic.len() > MAX_TOPIC_BYTES {
                return Err(WireError::too_large(
                    "a digest topic",
                    MAX_TOPIC_BYTES,
                    topic.len(),
                ));
            }
            out.string(topic)?;
            out.long(i64::from_ne_bytes(generation.to_ne_bytes()))?;
        }
        Ok(())
    }

    /// Reads the message.
    ///
    /// # Errors
    ///
    /// As the read it makes, or [`WireError::Malformed`] for too many entries
    /// or an empty or over-long topic.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        let count = input.vint("a digest count")?;
        let count = usize::try_from(count)
            .ok()
            .filter(|c| *c <= MAX_DIGEST)
            .ok_or_else(|| WireError::malformed("a digest", "entry count"))?;
        // ALLOC: at most MAX_DIGEST entries.
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let topic = input.string("a digest topic")?;
            if topic.is_empty() || topic.len() > MAX_TOPIC_BYTES {
                return Err(WireError::malformed("a digest", "topic length"));
            }
            let generation = u64::from_ne_bytes(input.long("a digest generation")?.to_ne_bytes());
            entries.push((topic, generation));
        }
        Ok(Self { entries })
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
                id: u64::MAX - 7,
                ttl: 6,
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
    fn a_hint_from_an_older_node_has_no_id_and_no_hops() {
        let mut bytes = Vec::new();
        Output::new(&mut bytes, 64).string("core/x").expect("write");
        let read = ChangedRequest::read(&mut Input::new(&bytes)).expect("read");
        assert_eq!((read.id, read.ttl), (0, 0));
        // An id with no hop count is cut short, not guessed.
        let mut cut = bytes.clone();
        Output::new(&mut cut, 64).long(5).expect("write");
        assert!(ChangedRequest::read(&mut Input::new(&cut)).is_err());
    }

    #[test]
    fn an_empty_over_long_or_truncated_hint_is_refused() {
        assert!(ChangedRequest::read(&mut Input::new(&[])).is_err());
        assert!(ChangedRequest::read(&mut Input::new(&[0])).is_err());
        assert!(ChangedRequest::read(&mut Input::new(&[5, b'a'])).is_err());
        let long = ChangedRequest {
            topic: "t".repeat(MAX_TOPIC_BYTES + 1),
            id: 1,
            ttl: 1,
        };
        assert!(long.write(&mut Output::new(&mut Vec::new(), 512)).is_err());
        let mut bytes = Vec::new();
        Output::new(&mut bytes, 512)
            .string(&"t".repeat(MAX_TOPIC_BYTES + 1))
            .expect("write");
        assert!(ChangedRequest::read(&mut Input::new(&bytes)).is_err());
    }

    #[test]
    fn a_digest_round_trips_and_a_bad_one_is_refused() {
        let digest = Digest {
            entries: vec![
                ("core/cluster-settings".to_owned(), u64::MAX - 3),
                ("p/x".to_owned(), 7),
            ],
        };
        let mut bytes = Vec::new();
        digest
            .write(&mut Output::new(&mut bytes, 512))
            .expect("write");
        assert_eq!(Digest::read(&mut Input::new(&bytes)).expect("read"), digest);
        let empty = Digest::default();
        let mut none = Vec::new();
        empty.write(&mut Output::new(&mut none, 8)).expect("write");
        assert_eq!(Digest::read(&mut Input::new(&none)).expect("read"), empty);
        let many = Digest {
            entries: (0..=MAX_DIGEST).map(|i| (format!("t{i}"), 1)).collect(),
        };
        assert!(many.write(&mut Output::new(&mut Vec::new(), 4096)).is_err());
        let mut over = Vec::new();
        Output::new(&mut over, 16)
            .vint(i32::try_from(MAX_DIGEST + 1).unwrap())
            .expect("write");
        assert!(Digest::read(&mut Input::new(&over)).is_err());
        assert!(Digest::read(&mut Input::new(&[])).is_err());
        let mut blank = Vec::new();
        {
            let mut out = Output::new(&mut blank, 64);
            out.vint(1).expect("write");
            out.string("").expect("write");
            out.long(1).expect("write");
        }
        assert!(Digest::read(&mut Input::new(&blank)).is_err());
    }
}
