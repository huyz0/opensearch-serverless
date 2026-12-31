//! The pull a follower node sends the node that reads a leader bucket for
//! the cluster (docs/specs/replication AC-23): the remote, the bucket, and
//! for each member the node follows the digest of the commit it last saw.
//! The answer names only the members whose commit is not that one, or says
//! to read the bucket itself.
//!
//! The action exists only between Rust nodes; a node that does not know it
//! refuses it, and the follower reads the bucket itself.

use crate::error::WireError;
use crate::stream::{Input, Output, TaskId};

/// `internal:serverless/replication/leader_poll`.
pub const LEADER_POLL_ACTION: &str = "internal:serverless/replication/leader_poll";

/// The bytes of a commit digest.
pub const DIGEST_BYTES: usize = 16;

/// One member a follower node asks about.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Asked {
    /// The member index's uuid.
    pub uuid: String,
    /// The digest of the member's commit the follower last saw, if any.
    pub seen: Option<[u8; DIGEST_BYTES]>,
}

/// The ask.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LeaderPollRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The remote the leader is read from.
    pub alias: String,
    /// The leader bucket.
    pub bucket: String,
    /// The members asked about.
    pub members: Vec<Asked>,
    /// The newest generation of the bucket's manifest the asker has read
    /// or been answered from: an answer from an older read is no use.
    pub min_generation: u64,
}

impl LeaderPollRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        out.string(&self.alias)?;
        out.string(&self.bucket)?;
        out.count(self.members.len())?;
        for member in &self.members {
            out.string(&member.uuid)?;
            match &member.seen {
                Some(digest) => {
                    out.bool(true)?;
                    out.bytes(digest)?;
                }
                None => out.bool(false)?,
            }
        }
        out.vlong(i64::try_from(self.min_generation).unwrap_or(i64::MAX))
    }

    /// Reads the request.
    ///
    /// # Errors
    ///
    /// As the reads it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a leader poll";
        let parent = TaskId::read(input)?;
        let alias = input.string(WHAT)?;
        let bucket = input.string(WHAT)?;
        // Each member is at least an empty uuid and a flag.
        let n = input.count(2, WHAT)?;
        // ALLOC: one entry a member asked about, bounded by the bytes the ask holds.
        let mut members = Vec::with_capacity(n);
        for _ in 0..n {
            let uuid = input.string(WHAT)?;
            let seen = if input.bool(WHAT)? {
                let bytes = input.take(DIGEST_BYTES, WHAT)?;
                let mut digest = [0u8; DIGEST_BYTES];
                digest.copy_from_slice(bytes);
                Some(digest)
            } else {
                None
            };
            members.push(Asked { uuid, seen });
        }
        let min_generation = u64::try_from(input.vlong(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a generation is not negative"))?;
        Ok(Self {
            parent,
            alias,
            bucket,
            members,
            min_generation,
        })
    }
}

/// What the poller found of one member whose commit was not the one seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Member {
    /// Its commit.
    Commit(Vec<u8>),
    /// It has published no commit yet.
    NoCommit,
    /// The bucket's manifest does not name it, or is of another bucket.
    NotAMember,
    /// Its entry could not be read, and why.
    Unreadable(String),
}

/// The answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaderPollResponse {
    /// The members whose commit is not the one seen, by uuid, from the
    /// manifest read at `generation` (0 when the bucket has published
    /// nothing); a member not listed is unchanged.
    Changed {
        /// The register generation of the read answered from.
        generation: u64,
        /// The members that moved.
        members: Vec<(String, Member)>,
    },
    /// The follower reads the bucket itself, and why: the poller could not
    /// read it, or the answer would pass its byte cap.
    ReadYourself(String),
}

impl LeaderPollResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        match self {
            Self::Changed {
                generation,
                members,
            } => {
                out.bool(true)?;
                out.vlong(i64::try_from(*generation).unwrap_or(i64::MAX))?;
                out.count(members.len())?;
                for (uuid, member) in members {
                    out.string(uuid)?;
                    match member {
                        Member::Commit(commit) => {
                            out.vlong(0)?;
                            out.bytes_reference(commit)?;
                        }
                        Member::NoCommit => out.vlong(1)?,
                        Member::NotAMember => out.vlong(2)?,
                        Member::Unreadable(why) => {
                            out.vlong(3)?;
                            out.string(why)?;
                        }
                    }
                }
                Ok(())
            }
            Self::ReadYourself(why) => {
                out.bool(false)?;
                out.string(why)
            }
        }
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// As the reads it makes, and a member kind it does not know.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a leader poll answer";
        if !input.bool(WHAT)? {
            return Ok(Self::ReadYourself(input.string(WHAT)?));
        }
        let generation = u64::try_from(input.vlong(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a generation is not negative"))?;
        // Each member is at least an empty uuid and a kind.
        let n = input.count(2, WHAT)?;
        // ALLOC: one entry a member that moved, bounded by the bytes the answer holds.
        let mut members = Vec::with_capacity(n);
        for _ in 0..n {
            let uuid = input.string(WHAT)?;
            let member = match input.vlong(WHAT)? {
                // ALLOC: one commit a member that moved, bounded by the answer's bytes.
                0 => Member::Commit(input.bytes_reference(WHAT)?.to_vec()),
                1 => Member::NoCommit,
                2 => Member::NotAMember,
                3 => Member::Unreadable(input.string(WHAT)?),
                _ => return Err(WireError::malformed(WHAT, "a member kind from 0 to 3")),
            };
            members.push((uuid, member));
        }
        Ok(Self::Changed {
            generation,
            members,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round<T>(
        value: &T,
        write: impl Fn(&T, &mut Output<'_>) -> Result<(), WireError>,
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut out = Output::new(&mut buf, 1 << 20);
        write(value, &mut out).unwrap();
        buf
    }

    #[test]
    fn a_poll_and_each_kind_of_answer_read_back_as_written() {
        let ask = LeaderPollRequest {
            parent: TaskId::default(),
            alias: "east".to_owned(),
            bucket: "s01-0".to_owned(),
            members: vec![
                Asked {
                    uuid: "Lu1".to_owned(),
                    seen: Some([7; DIGEST_BYTES]),
                },
                Asked {
                    uuid: "Lu2".to_owned(),
                    seen: None,
                },
            ],
            min_generation: 41,
        };
        let bytes = round(&ask, LeaderPollRequest::write);
        assert_eq!(
            LeaderPollRequest::read(&mut Input::new(&bytes)).unwrap(),
            ask
        );
        for answer in [
            LeaderPollResponse::Changed {
                generation: 9,
                members: vec![
                    ("Lu1".to_owned(), Member::Commit(b"{}".to_vec())),
                    ("Lu2".to_owned(), Member::NoCommit),
                    ("Lu3".to_owned(), Member::NotAMember),
                    ("Lu4".to_owned(), Member::Unreadable("bad".to_owned())),
                ],
            },
            LeaderPollResponse::Changed {
                generation: 0,
                members: Vec::new(),
            },
            LeaderPollResponse::ReadYourself("past the cap".to_owned()),
        ] {
            let bytes = round(&answer, LeaderPollResponse::write);
            assert_eq!(
                LeaderPollResponse::read(&mut Input::new(&bytes)).unwrap(),
                answer
            );
        }
    }

    #[test]
    fn an_unknown_member_kind_or_a_short_digest_is_refused() {
        let mut buf = Vec::new();
        let mut out = Output::new(&mut buf, 1 << 20);
        out.bool(true).unwrap();
        out.vlong(1).unwrap();
        out.count(1).unwrap();
        out.string("Lu1").unwrap();
        out.vlong(4).unwrap();
        assert!(LeaderPollResponse::read(&mut Input::new(&buf)).is_err());
        let mut buf = Vec::new();
        let mut out = Output::new(&mut buf, 1 << 20);
        TaskId::default().write(&mut out).unwrap();
        out.string("east").unwrap();
        out.string("s01-0").unwrap();
        out.count(1).unwrap();
        out.string("Lu1").unwrap();
        out.bool(true).unwrap();
        out.bytes(&[1, 2, 3]).unwrap();
        assert!(LeaderPollRequest::read(&mut Input::new(&buf)).is_err());
    }
}
