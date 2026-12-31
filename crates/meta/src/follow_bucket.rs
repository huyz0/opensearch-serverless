//! One read of a leader's shared bucket for every follow of its members
//! (`docs/specs/replication` AC-22): the bucket's manifest register holds
//! each member's commit inline, so a node reads it once and steps each
//! follower it holds of the bucket from that read.

use oss_format::bucket_manifest_key;

use oss_format::{parse_bucket_member, plain_bucket_manifest, plain_bucket_manifest_length};

use crate::follow_apply::{FollowCopy, Followed, Seen, ShardAt};
use crate::snapshot_restore::{CopyBuffers, RestoreError};

/// A leader bucket's manifest register as one read found it, its bytes
/// kept whole: each follow decodes only its own member from them.
#[derive(Debug)]
pub struct LeaderBucket {
    bytes: Vec<u8>,
    generation: u64,
}

impl LeaderBucket {
    /// The bytes [`Self::of`] keeps of register `bytes`, to reserve before:
    /// the register's, or its decompressed body's when it is compressed.
    #[must_use]
    pub fn kept_length(bytes: &[u8]) -> usize {
        bytes.len().max(plain_bucket_manifest_length(bytes))
    }

    /// The register's `bytes`, as read at `generation`, kept with the body
    /// decompressed once, so each follow's decode of its member walks it
    /// without decompressing again.
    ///
    /// # Errors
    ///
    /// A header or compressed body that cannot be read.
    pub fn of(bytes: &[u8], generation: u64) -> Result<Self, RestoreError> {
        // ALLOC: one register's bytes, its body decompressed, reserved by the caller at kept_length.
        let bytes = plain_bucket_manifest(bytes)?.into_owned();
        Ok(Self { bytes, generation })
    }

    /// The register generation the read found, for diagnostics: a member's
    /// commit, not this, says whether it moved.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Member `uuid`'s published commit and the read's generation, `None`
    /// before its first commit. Decodes that member only, so another
    /// member this reader cannot read fails no follow but its own.
    ///
    /// # Errors
    ///
    /// [`RestoreError::Unsupported`] when the manifest is not of `bucket`
    /// or does not name `uuid` as a member; a format error when it cannot
    /// be read.
    pub fn commit_of(
        &self,
        bucket: &str,
        uuid: &str,
    ) -> Result<Option<(Vec<u8>, u64)>, RestoreError> {
        member_commit(&self.bytes, (bucket, uuid), self.generation)
    }
}

impl FollowCopy {
    /// Whether leader shard `(index, uuid, shard)` is sealed for a move to
    /// another serverless cluster: a member's entry in its bucket's
    /// manifest says so, or else the shard's head at `head_key` (the
    /// caller's, as the leader's heads are keyed) does, for incarnation
    /// `uuid`. A sealed shard lands no commit until its seal is lifted, so
    /// a commit read after this answers `true` is the shard's last. One GET.
    ///
    /// # Errors
    ///
    /// The store failing, a register that does not parse, or a member's
    /// manifest not of its bucket.
    pub fn leader_sealed(
        &self,
        (_, uuid, shard): ShardAt<'_>,
        head_key: &str,
        buf: &mut [u8],
    ) -> Result<bool, RestoreError> {
        let Some(bucket) = self.leader_bucket() else {
            let Some(read) = self.leader_state().read(head_key, buf)? else {
                return Ok(false);
            };
            let head = oss_format::ShardHead::parse(buf.get(..read.len).unwrap_or_default())?;
            return Ok(head.sealed && head.index_uuid.as_deref() == Some(uuid));
        };
        one_shard(shard)?;
        let key = bucket_manifest_key(self.leader_base(), bucket)?;
        let Some(read) = self.leader_state().read(&key, buf)? else {
            return Ok(false);
        };
        let entry = parse_bucket_member(buf.get(..read.len).unwrap_or_default(), uuid)?;
        match entry.member {
            Some(member) if entry.bucket == bucket => Ok(member.sealed),
            _ => Err(RestoreError::Unsupported(NOT_A_MEMBER)),
        }
    }

    /// [`Self::follow_shard_seen`], with the leader commit `given` as a
    /// read of it already found it, or read here when `None`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn step_seen(
        &self,
        (leader, follower): (ShardAt<'_>, ShardAt<'_>),
        given: Option<Option<(Vec<u8>, u64)>>,
        record_buf: &mut [u8],
        buffers: &mut CopyBuffers<'_>,
        (cancel, may_land): (&dyn Fn() -> bool, &dyn Fn() -> bool),
        seen: &mut Seen,
        may_create: bool,
    ) -> Result<Followed, RestoreError> {
        let held = *seen;
        *seen = Seen::default();
        if given.is_some() {
            one_shard(leader.2)?;
        }
        let step = self.step(
            (leader, follower),
            given,
            record_buf,
            buffers,
            (cancel, may_land),
            (held, seen),
            may_create,
        );
        if step.is_err() {
            *seen = Seen::default();
        }
        step
    }

    /// Reads the leader's bucket `bucket`'s manifest, one GET, into `buf`:
    /// its length and generation, `None` when the bucket has published
    /// nothing. The caller keeps the bytes as a [`LeaderBucket`].
    ///
    /// # Errors
    ///
    /// The store failing.
    pub fn read_leader_bucket(
        &self,
        bucket: &str,
        buf: &mut [u8],
    ) -> Result<Option<(usize, u64)>, RestoreError> {
        let key = bucket_manifest_key(self.leader_base(), bucket)?;
        Ok(self
            .leader_state()
            .read(&key, buf)?
            .map(|read| (read.len, read.generation)))
    }

    /// [`Self::follow_shard_seen`] of a bucket member's follower, from
    /// `commit`, its commit as a [`LeaderBucket`] read gave it: no read of
    /// the leader here.
    ///
    /// # Errors
    ///
    /// As [`Self::follow_shard_seen`].
    #[allow(clippy::too_many_arguments)]
    pub fn follow_shard_given(
        &self,
        (leader, follower): (ShardAt<'_>, ShardAt<'_>),
        commit: Option<(Vec<u8>, u64)>,
        record_buf: &mut [u8],
        buffers: &mut CopyBuffers<'_>,
        (cancel, may_land): (&dyn Fn() -> bool, &dyn Fn() -> bool),
        seen: &mut Seen,
        may_create: bool,
    ) -> Result<Followed, RestoreError> {
        self.step_seen(
            (leader, follower),
            Some(commit),
            record_buf,
            buffers,
            (cancel, may_land),
            seen,
            may_create,
        )
    }
}

/// The first 128 bits of the SHA-256 of a leader commit's bytes: what a
/// step remembers of it, and what a follower node tells a leader poller.
#[must_use]
pub fn digest(commit: &[u8]) -> [u8; 16] {
    use sha2::{Digest, Sha256};
    let full = Sha256::digest(commit);
    let mut out = [0u8; 16];
    out.copy_from_slice(full.get(..16).unwrap_or(&[0u8; 16]));
    out
}

/// Why a step from a bucket member stops: the bucket's manifest no longer
/// names the leader as its member.
pub const NOT_A_MEMBER: &str = "the leader index is not a member of the bucket it was followed in";

/// A member of a shared bucket is one shard, shard 0, as the reader reads it.
pub(crate) fn one_shard(shard: u32) -> Result<(), RestoreError> {
    if shard == 0 {
        Ok(())
    } else {
        Err(RestoreError::Unsupported(
            "a member of a shared bucket has one shard",
        ))
    }
}

/// Member `uuid`'s commit in bucket manifest `value` of `bucket`, read at
/// `generation`: only that member is decoded.
pub(crate) fn member_commit(
    value: &[u8],
    (bucket, uuid): (&str, &str),
    generation: u64,
) -> Result<Option<(Vec<u8>, u64)>, RestoreError> {
    let entry = parse_bucket_member(value, uuid)?;
    match entry.member {
        Some(member) if entry.bucket == bucket => {
            Ok(member.commit.map(|commit| (commit, generation)))
        }
        _ => Err(RestoreError::Unsupported(NOT_A_MEMBER)),
    }
}
