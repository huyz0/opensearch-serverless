//! A node that has joined tells its peers: `AnnounceRequest` and its answer.
//!
//! Rust nodes send this to each other only; the Java shell has no such
//! action, and a node that gets "no handler" for it loses nothing, because
//! the announce only hurries what the next read of the lease register would
//! show.

use crate::error::WireError;
use crate::stream::{Input, Output};

/// `internal:serverless/lease/announce`.
pub const ANNOUNCE_ACTION: &str = "internal:serverless/lease/announce";

/// `internal:serverless/lease/leave`: a node told to stop names itself, with
/// the same request and answer as the announce. The peer stops placing
/// shards on it; nothing is read from the store.
pub const LEAVE_ACTION: &str = "internal:serverless/lease/leave";

/// `internal:serverless/lease/view`: a node asks a peer for the fleet view it
/// holds and the age of the store read it derives from. The request has no
/// body. Rust nodes send this to each other only; a node that gets "no
/// handler" reads the store instead.
pub const VIEW_ACTION: &str = "internal:serverless/lease/view";

/// `internal:serverless/lease/heartbeat`: a watcher pings a node it watches
/// and the node answers with its own fresh fields. Rust nodes send this to
/// each other only; a node with no handler is alive by its lease and is
/// never pinged.
pub const HEARTBEAT_ACTION: &str = "internal:serverless/lease/heartbeat";

/// `internal:serverless/lease/dead`: a node that recorded a verdict tells the
/// node it declared dead, with a [`HeartbeatRequest`] and a probe-shaped
/// answer, so a node that is in fact alive renews at once. A node with no
/// handler learns at its next renewal, as before.
pub const DEAD_ACTION: &str = "internal:serverless/lease/dead";

/// A watcher's ping: who asks, and which process it believes it is asking.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HeartbeatRequest {
    /// The watcher's node id.
    pub from: String,
    /// The ephemeral id of the process the watcher pings; a restarted node
    /// answers that it is not that process.
    pub ephemeral_id: String,
}

impl HeartbeatRequest {
    /// Writes the ping.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.string(&self.from)?;
        out.string(&self.ephemeral_id)
    }

    /// Reads the ping.
    ///
    /// # Errors
    ///
    /// As the read it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            from: input.string("a heartbeat")?,
            ephemeral_id: input.string("a heartbeat")?,
        })
    }
}

/// The watched node's answer: whether it is the process pinged, and the
/// fields that change faster than a lease is renewed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeartbeatAck {
    /// Whether the answering process is the one the ping named.
    pub same_process: bool,
    /// Shards held.
    pub held: i32,
    /// The most shards it takes.
    pub cap: i32,
    /// Shards in use.
    pub in_use: i32,
    /// Placements refused.
    pub refused: i32,
    /// Whether the node is draining.
    pub draining: bool,
}

impl HeartbeatAck {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.bool(self.same_process)?;
        for v in [self.held, self.cap, self.in_use, self.refused] {
            out.int(v)?;
        }
        out.bool(self.draining)
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// As the read it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            same_process: input.bool("a heartbeat answer")?,
            held: input.int("a heartbeat answer")?,
            cap: input.int("a heartbeat answer")?,
            in_use: input.int("a heartbeat answer")?,
            refused: input.int("a heartbeat answer")?,
            draining: input.bool("a heartbeat answer")?,
        })
    }
}

/// The most leases a view answer carries, either list.
pub const MAX_VIEW_LEASES: usize = 4096;

/// A peer's fleet view: leases as their own bytes, which the receiver parses.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ViewResponse {
    /// How long ago the store read behind the view was, by the giver's clock.
    pub age_millis: i64,
    /// The members index's generation at that read.
    pub index_generation: u64,
    /// The live members' leases.
    pub live: Vec<Vec<u8>>,
    /// The dead members' leases that name write-log epochs.
    pub dead: Vec<Vec<u8>>,
}

impl ViewResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit or [`MAX_VIEW_LEASES`].
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        for list in [&self.live, &self.dead] {
            if list.len() > MAX_VIEW_LEASES {
                return Err(WireError::too_large(
                    "a lease view",
                    MAX_VIEW_LEASES,
                    list.len(),
                ));
            }
        }
        out.long(self.age_millis)?;
        out.long(i64::from_ne_bytes(self.index_generation.to_ne_bytes()))?;
        for list in [&self.live, &self.dead] {
            out.count(list.len())?;
            for lease in list {
                out.bytes_reference(lease)?;
            }
        }
        Ok(())
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// As the read it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        let age_millis = input.long("a lease view")?;
        let index_generation = u64::from_ne_bytes(input.long("a lease view")?.to_ne_bytes());
        // ALLOC: two lists of at most MAX_VIEW_LEASES leases, each bounded by the bytes present.
        let mut lists: [Vec<Vec<u8>>; 2] = [Vec::new(), Vec::new()];
        for list in &mut lists {
            let count = input.count(1, "a lease view")?;
            if count > MAX_VIEW_LEASES {
                return Err(WireError::too_large("a lease view", MAX_VIEW_LEASES, count));
            }
            for _ in 0..count {
                // ALLOC: one lease a member, at most MAX_VIEW_LEASES.
                list.push(input.bytes_reference("a lease view")?.to_vec());
            }
        }
        let [live, dead] = lists;
        Ok(Self {
            age_millis,
            index_generation,
            live,
            dead,
        })
    }
}

/// A joined or leaving node naming itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AnnounceRequest {
    /// The joiner's node id.
    pub node_id: String,
    /// The joiner's ephemeral id: a restart keeps the node id and changes it.
    pub ephemeral_id: String,
}

impl AnnounceRequest {
    /// Writes the message.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.string(&self.node_id)?;
        out.string(&self.ephemeral_id)
    }

    /// Reads the message.
    ///
    /// # Errors
    ///
    /// As the read it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            node_id: input.string("a lease announce")?,
            ephemeral_id: input.string("a lease announce")?,
        })
    }
}

/// A peer's answer to an announce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AnnounceResponse {
    /// Whether the peer read the fleet's leases because of it.
    pub refreshed: bool,
}

impl AnnounceResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.bool(self.refreshed)
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// As the read it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            refreshed: input.bool("a lease announce's answer")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_announce_round_trips() {
        let request = AnnounceRequest {
            node_id: "node-7".to_owned(),
            ephemeral_id: "e-1".to_owned(),
        };
        let mut bytes = Vec::new();
        request
            .write(&mut Output::new(&mut bytes, 64))
            .expect("write");
        assert_eq!(
            AnnounceRequest::read(&mut Input::new(&bytes)).expect("read"),
            request
        );
        for refreshed in [true, false] {
            let mut bytes = Vec::new();
            AnnounceResponse { refreshed }
                .write(&mut Output::new(&mut bytes, 8))
                .expect("write");
            assert_eq!(
                AnnounceResponse::read(&mut Input::new(&bytes)).expect("read"),
                AnnounceResponse { refreshed }
            );
        }
    }

    #[test]
    fn a_truncated_or_empty_announce_is_refused() {
        assert!(AnnounceRequest::read(&mut Input::new(&[])).is_err());
        assert!(AnnounceRequest::read(&mut Input::new(&[5, b'a'])).is_err());
        // The node id alone is not enough.
        assert!(AnnounceRequest::read(&mut Input::new(&[1, b'a'])).is_err());
        assert!(AnnounceResponse::read(&mut Input::new(&[])).is_err());
    }

    #[test]
    fn a_view_round_trips_and_a_truncated_or_oversized_one_is_refused() {
        let view = ViewResponse {
            age_millis: 4_321,
            index_generation: u64::MAX - 2,
            live: vec![b"lease-a".to_vec(), b"lease-b".to_vec()],
            dead: vec![b"lease-c".to_vec()],
        };
        let mut bytes = Vec::new();
        view.write(&mut Output::new(&mut bytes, 1024))
            .expect("write");
        assert_eq!(
            ViewResponse::read(&mut Input::new(&bytes)).expect("read"),
            view
        );
        assert!(ViewResponse::read(&mut Input::new(&bytes[..bytes.len() - 3])).is_err());
        assert!(ViewResponse::read(&mut Input::new(&[])).is_err());
        let long = ViewResponse {
            live: vec![Vec::new(); MAX_VIEW_LEASES + 1],
            ..ViewResponse::default()
        };
        assert!(
            long.write(&mut Output::new(&mut Vec::new(), 1 << 20))
                .is_err()
        );
    }

    #[test]
    fn a_heartbeat_and_its_answer_round_trip_and_a_truncated_one_is_refused() {
        let ping = HeartbeatRequest {
            from: "n1".to_owned(),
            ephemeral_id: "e-9".to_owned(),
        };
        let mut bytes = Vec::new();
        ping.write(&mut Output::new(&mut bytes, 64)).expect("write");
        assert_eq!(
            HeartbeatRequest::read(&mut Input::new(&bytes)).expect("read"),
            ping
        );
        assert!(HeartbeatRequest::read(&mut Input::new(&bytes[..bytes.len() - 1])).is_err());
        let ack = HeartbeatAck {
            same_process: true,
            held: 3,
            cap: 100,
            in_use: 7,
            refused: -1,
            draining: true,
        };
        let mut bytes = Vec::new();
        ack.write(&mut Output::new(&mut bytes, 64)).expect("write");
        assert_eq!(
            HeartbeatAck::read(&mut Input::new(&bytes)).expect("read"),
            ack
        );
        assert!(HeartbeatAck::read(&mut Input::new(&bytes[..bytes.len() - 1])).is_err());
        assert!(HeartbeatAck::read(&mut Input::new(&[])).is_err());
    }

    /// Provisional: the payload bytes of one ping and its answer for typical ids.
    #[test]
    #[ignore = "a measurement, run with --ignored --nocapture"]
    fn measure_the_ping_payload() {
        let mut ask = Vec::new();
        HeartbeatRequest {
            from: "opensearch-serverless-reader-0123".to_owned(),
            ephemeral_id: "Zk3pWq9RTeS2mYxA1b7NfQ".to_owned(),
        }
        .write(&mut Output::new(&mut ask, 256))
        .expect("write");
        let mut answer = Vec::new();
        HeartbeatAck {
            same_process: true,
            held: 12,
            cap: 100,
            in_use: 7,
            refused: 0,
            draining: false,
        }
        .write(&mut Output::new(&mut answer, 256))
        .expect("write");
        println!(
            "ping payload {} B, ack payload {} B",
            ask.len(),
            answer.len()
        );
    }
}
