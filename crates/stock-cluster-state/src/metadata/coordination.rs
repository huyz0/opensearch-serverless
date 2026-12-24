//! The coordination layer's metadata: the term and the voting
//! configurations.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/coordination/CoordinationMetadata.java`
//! at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::error::StateError;
use crate::map::Set;
use crate::wire::{read_list, write_strings};

const WHAT: &str = "coordination metadata";

/// A node excluded from voting.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VotingConfigExclusion {
    /// Its node id.
    pub node_id: String,
    /// Its node name.
    pub node_name: String,
}

/// `CoordinationMetadata`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CoordinationMetadata {
    /// The current term.
    pub term: i64,
    /// The node ids of the last committed voting configuration.
    pub last_committed: Set<String>,
    /// The node ids of the last accepted voting configuration.
    pub last_accepted: Set<String>,
    /// Nodes excluded from voting.
    pub exclusions: Set<VotingConfigExclusion>,
}

impl CoordinationMetadata {
    /// `new CoordinationMetadata(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let term = input.long(WHAT)?;
        let last_committed = Set::from_vec(input.string_array(WHAT)?);
        let last_accepted = Set::from_vec(input.string_array(WHAT)?);
        let exclusions = read_list(input, 2, WHAT, |i| {
            Ok(VotingConfigExclusion {
                node_id: i.string(WHAT)?,
                node_name: i.string(WHAT)?,
            })
        })?;
        Ok(Self {
            term,
            last_committed,
            last_accepted,
            exclusions: Set::from_vec(exclusions),
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.long(self.term)?;
        write_strings(out, self.last_committed.as_slice())?;
        write_strings(out, self.last_accepted.as_slice())?;
        out.count(self.exclusions.len())?;
        for exclusion in self.exclusions.as_slice() {
            out.string(&exclusion.node_id)?;
            out.string(&exclusion.node_name)?;
        }
        Ok(())
    }
}
