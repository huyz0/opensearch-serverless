//! The committed bytes of each shard of the index a rollover leaves, for
//! `max_size` and `max_primary_shard_size`: one register read a shard, from
//! the live commit's manifest, as `_cat/indices` reads `store.size`.

use oss_coordinator::route::resolve::Refusal;

use super::RolloverService;

/// The most shards whose commits one rollover reads.
const MAX_SHARD_READS: usize = 100;

/// Where an index's commits are kept.
pub(super) struct Placement {
    pub uuid: String,
    pub bucket: Option<String>,
}

fn unreadable(name: &str, shard: u32, why: &str) -> Refusal {
    Refusal::new(
        501,
        "unsupported_condition",
        // ALLOC: error path; one message.
        format!("a size condition cannot be evaluated: shard [{shard}] of [{name}] {why}"),
    )
}

impl RolloverService {
    /// The bytes of each of `shards`' live commit, counted once.
    ///
    /// # Errors
    ///
    /// A refusal for more than [`MAX_SHARD_READS`] shards, and for a shard
    /// whose commit cannot be read or records no file lengths: a size is
    /// never a short sum.
    pub(super) fn shard_bytes(
        &self,
        name: &str,
        at: &Placement,
        shards: &[u32],
    ) -> Result<Vec<u64>, Refusal> {
        if shards.len() > MAX_SHARD_READS {
            return Err(Refusal::new(
                400,
                "too_many_shards",
                // ALLOC: error path; one message.
                format!(
                    "a size condition reads each shard's commit, and [{name}] has {} shards; at most \
                     {MAX_SHARD_READS} are read a request",
                    shards.len()
                ),
            ));
        }
        // ALLOC: one buffer a rollover, of the size the request already holds.
        let mut buf = vec![0u8; self.buffer_bytes];
        // ALLOC: one entry a shard, at most MAX_SHARD_READS.
        let mut out = Vec::with_capacity(shards.len());
        for &shard in shards {
            let commit = self
                .descriptors
                .commit_segments(name, &at.uuid, at.bucket.as_deref(), shard, &mut buf)
                .map_err(|_| unreadable(name, shard, "has a commit that cannot be read"))?
                .ok_or_else(|| unreadable(name, shard, "has published no commit"))?;
            out.push(
                commit
                    .bytes
                    .ok_or_else(|| unreadable(name, shard, "records no file lengths"))?,
            );
        }
        Ok(out)
    }
}
