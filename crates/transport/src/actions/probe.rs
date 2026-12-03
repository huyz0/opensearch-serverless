//! The indirect probe of a silent node (spec `docs/specs/lease-heartbeat`):
//! a watcher that stopped hearing a node asks another peer to ping it, so
//! one broken link between two nodes is not read as a dead node.

use crate::error::WireError;
use crate::stream::{Input, Output};

/// `internal:serverless/lease/probe`: ask a peer to ping a node and say
/// whether it answered. Rust nodes send this to each other only.
pub const PROBE_ACTION: &str = "internal:serverless/lease/probe";

/// Who is asking, and which process of which node to ping.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProbeRequest {
    /// The asking node's id.
    pub from: String,
    /// The node to ping.
    pub target: String,
    /// The process of `target` the asker believes is there.
    pub ephemeral_id: String,
}

impl ProbeRequest {
    /// Writes the message.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.string(&self.from)?;
        out.string(&self.target)?;
        out.string(&self.ephemeral_id)
    }

    /// Reads the message.
    ///
    /// # Errors
    ///
    /// As the read it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            from: input.string("a probe")?,
            target: input.string("a probe")?,
            ephemeral_id: input.string("a probe")?,
        })
    }
}

/// The probed peer's answer: whether the node answered its ping, as the
/// process named.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProbeAnswer {
    /// Whether the target answered as the process named.
    pub answered: bool,
}

impl ProbeAnswer {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.bool(self.answered)
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// As the read it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            answered: input.bool("a probe's answer")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_and_its_answer_round_trip_and_a_truncated_one_is_refused() {
        let probe = ProbeRequest {
            from: "n1".to_owned(),
            target: "n2".to_owned(),
            ephemeral_id: "e-2".to_owned(),
        };
        let mut bytes = Vec::new();
        probe
            .write(&mut Output::new(&mut bytes, 64))
            .expect("write");
        assert_eq!(
            ProbeRequest::read(&mut Input::new(&bytes)).expect("read"),
            probe
        );
        assert!(ProbeRequest::read(&mut Input::new(&bytes[..bytes.len() - 1])).is_err());
        for answered in [true, false] {
            let mut bytes = Vec::new();
            ProbeAnswer { answered }
                .write(&mut Output::new(&mut bytes, 8))
                .expect("write");
            assert_eq!(
                ProbeAnswer::read(&mut Input::new(&bytes)).expect("read"),
                ProbeAnswer { answered }
            );
        }
        assert!(ProbeAnswer::read(&mut Input::new(&[])).is_err());
    }
}
