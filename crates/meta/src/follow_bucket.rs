//! One read of a leader's shared bucket for every follow of its members
//! (`docs/specs/replication` AC-22): the bucket's manifest register holds
//! each member's commit inline, so a node reads it once and steps each
//! follower it holds of the bucket from that read.

use oss_format::{BucketManifest, bucket_manifest_key};

use crate::follow_apply::{FollowCopy, Followed, NOT_A_MEMBER, Seen, ShardAt};
use crate::snapshot_restore::{CopyBuffers, RestoreError};

/// A leader bucket's manifest as one read found it.
#[derive(Debug)]
pub struct LeaderBucket {
    manifest: BucketManifest,
    generation: u64,
    bytes: usize,
}

impl LeaderBucket {
    /// The register generation the read found, for diagnostics: a member's
    /// commit, not this, says whether it moved.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The register's bytes, which the parsed manifest is about the size of.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Member `uuid`'s published commit and the read's generation, `None`
    /// before its first commit.
    ///
    /// # Errors
    ///
    /// [`RestoreError::Unsupported`] when the manifest is not of `bucket`
    /// or does not name `uuid` as a member.
    pub fn commit_of(
        &self,
        bucket: &str,
        uuid: &str,
    ) -> Result<Option<(Vec<u8>, u64)>, RestoreError> {
        if self.manifest.bucket() != bucket {
            return Err(RestoreError::Unsupported(NOT_A_MEMBER));
        }
        let member = self
            .manifest
            .member(uuid)
            .ok_or(RestoreError::Unsupported(NOT_A_MEMBER))?;
        // ALLOC: one member's commit a follower stepped, at most one register.
        Ok(member.commit.clone().map(|c| (c, self.generation)))
    }
}

impl FollowCopy {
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

    /// Reads the leader's bucket `bucket`'s manifest, one GET, into `buf`
    /// and parses it whole: `None` when the bucket has published nothing.
    ///
    /// # Errors
    ///
    /// The store failing, or a register that is not a bucket manifest.
    pub fn read_leader_bucket(
        &self,
        bucket: &str,
        buf: &mut [u8],
    ) -> Result<Option<LeaderBucket>, RestoreError> {
        let key = bucket_manifest_key(self.leader_base(), bucket)?;
        let Some(read) = self.leader_state().read(&key, buf)? else {
            return Ok(None);
        };
        // ALLOC: one parsed manifest a read, bounded by the register `buf` holds.
        let manifest = BucketManifest::parse(buf.get(..read.len).unwrap_or_default())?;
        Ok(Some(LeaderBucket {
            manifest,
            generation: read.generation,
            bytes: read.len,
        }))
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

/// The first 128 bits of the SHA-256 of a leader commit's bytes.
pub(crate) fn digest(commit: &[u8]) -> [u8; 16] {
    use sha2::{Digest, Sha256};
    let full = Sha256::digest(commit);
    let mut out = [0u8; 16];
    out.copy_from_slice(full.get(..16).unwrap_or(&[0u8; 16]));
    out
}
