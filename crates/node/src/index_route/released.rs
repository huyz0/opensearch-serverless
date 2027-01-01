//! The create of an index released from a stock cluster (ADR 0218 section
//! 9, release): the index Java made, under its own uuid, its mapping and
//! settings as Java holds them, with no template or pin layered, its own
//! shards' prefix rather than a bucket's, and a write block held until the
//! release lifts it. The create asks the release's own check in place of
//! the store's, which refuses every name Java holds.

use oss_coordinator::indices::admin::check_name;
use oss_coordinator::indices::create::CreateRequest;
use oss_format::IndexRecord;
use oss_meta::CreateCheck;
use oss_rest::RestError;

use super::{IndexService, is_create_key, refusal, refuse};
use crate::doc_route::scratch::{Caller, Scratch};

/// The setting the release's write block is held by.
const WRITE_BLOCK: &str = "index.blocks.write";

/// What a released index is created with beside its request.
pub struct Released<'a> {
    /// The uuid Java gave the index, kept so the copied shards are found.
    pub uuid: &'a str,
    /// The check asked just before the register is created. Any check
    /// passed here replaces the store's own, so only the release's
    /// (`ReleaseOf` beside a stock cluster) belongs here.
    pub check: &'a dyn CreateCheck,
    /// Whether the create only checks: everything a create refuses is
    /// refused, and nothing is asked, recorded or written.
    pub dry: bool,
    /// The leader index a follower of cross-cluster replication follows:
    /// the follower is created marked with it (`FOLLOWER_KEY`), so no writer
    /// opens its shards until its follow's stop removes the mark.
    pub following: Option<&'a str>,
    /// Whether the index arrives from another serverless cluster in a slot
    /// move: the place check lets it be created in a slot moving here.
    pub arriving: bool,
}

impl IndexService {
    /// Creates `index` as Java held it: `asked` carries its shard count,
    /// mapping and settings, and no alias. The settings must all be ones a
    /// create reads; the bucket setting is forced off, since the copied
    /// shards are under the index's own prefix. Only `released.check` is
    /// asked, once, just before the register is created; a dry create
    /// stops before it. A node where every index is `ebs` releases none.
    ///
    /// # Errors
    ///
    /// A name, setting or mapping a create refuses, an alias, an
    /// `ebs`-only node, the check's refusal, or the create failing. Nothing
    /// is written on a refusal but the k-NN model references of the
    /// mapping, recorded before the check as for any create and pruned by
    /// the model's next delete.
    pub fn create_released(
        &self,
        scratch: &mut dyn Scratch,
        index: &str,
        mut asked: CreateRequest,
        released: &Released<'_>,
    ) -> Result<(), RestError> {
        // A copy arriving in a slot move may be a data stream's backing
        // index, named as the source's stream made it.
        check_name(index, !released.arriving).map_err(refusal)?;
        if !asked.aliases.is_empty() {
            return Err(refuse(
                400,
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!("a release of [{index}] creates no alias"),
            ));
        }
        if self.ebs_only {
            return Err(refuse(
                400,
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!("[{index}] cannot be released to a node where every index is ebs"),
            ));
        }
        crate::create_settings::refuse_others(&asked.settings, is_create_key)?;
        let bucket = oss_writer::bucket::policy::INDEX_POLICY.key();
        asked.settings.retain(|(key, _)| key != bucket);
        // ALLOC: one setting more on the release's create.
        asked
            .settings
            .push((bucket.to_owned(), Some("off".to_owned())));
        let mut caller = Caller::new(scratch, None);
        let uuid = self.build(&mut caller, index, asked, &[], Some(released))?;
        self.notify_created(&mut caller, index, &uuid);
        Ok(())
    }

    /// What `index` names in the catalog, for a release: the index's uuid,
    /// an empty uuid for an alias or a data stream (never a released one),
    /// `None` for nothing. One read, its buffer reserved from `scratch`.
    ///
    /// # Errors
    ///
    /// The buffer refused, or the register unreadable.
    pub fn held_uuid(
        &self,
        scratch: &mut dyn Scratch,
        index: &str,
    ) -> Result<Option<String>, RestError> {
        scratch.reserve(self.buffer_bytes)?;
        // ALLOC: one buffer a look, buffer_bytes, reserved above.
        let mut buf = vec![0u8; self.buffer_bytes];
        let found = self.descriptors.resolve_raw(index, &mut buf);
        scratch.release(self.buffer_bytes);
        match found
            .map_err(|e| refuse(503, "unavailable", e.to_string()))?
            .target
        {
            // ALLOC: one uuid a look.
            oss_meta::Target::Index(record) => Ok(Some(record.uuid.into_owned())),
            oss_meta::Target::Alias(_) => Ok(Some(String::new())),
            oss_meta::Target::Absent => Ok(None),
        }
    }

    /// Asks the store's create check, or for a release, whose own check is
    /// asked just before its register is created, only the store's place
    /// check: a dry release is refused what its create would be.
    pub(super) fn check_unless_released(
        &self,
        index: &str,
        released: Option<&Released<'_>>,
    ) -> Result<(), RestError> {
        match released {
            Some(released) if released.arriving => self
                .descriptors
                .check_place_arriving(index)
                .map_err(|e| super::create_failure(index, "", &e)),
            Some(_) => self
                .descriptors
                .check_place(index)
                .map_err(|e| super::create_failure(index, "", &e)),
            None => self.check_create(index),
        }
    }

    /// Creates `record`'s register, asking the release's check when it is
    /// a release; the register's generation.
    pub(super) fn create_record(
        &self,
        record: &IndexRecord<'_>,
        released: Option<&Released<'_>>,
        now: i64,
        buf: &mut [u8],
    ) -> Result<u64, oss_meta::MetaError> {
        match released {
            Some(released) if released.arriving => {
                self.descriptors
                    .create_arriving(record, released.check, now, buf)
            }
            Some(released) => self
                .descriptors
                .create_checked(record, released.check, now, buf),
            None => self.descriptors.create(record, now, buf),
        }
    }
}

/// The uuid a create gives its index: the released index's own, or a new one.
pub(super) fn uuid_for(released: Option<&Released<'_>>) -> Result<String, RestError> {
    match released {
        // ALLOC: one uuid a create.
        Some(released) => Ok(released.uuid.to_owned()),
        None => oss_meta::new_id().map_err(|e| refuse(500, "index_create_failure", e.to_string())),
    }
}

/// Holds a release's write block in the settings `read` keeps, sorted by
/// key: writes are refused until the release lifts it.
pub(super) fn block_if_released(read: &mut Vec<(String, String)>, released: Option<&Released<'_>>) {
    let Some(released) = released else {
        return;
    };
    let follower = oss_writer::bulk::FOLLOWER_KEY;
    read.retain(|(key, _)| key != WRITE_BLOCK && key != follower);
    // ALLOC: one setting more on the release's create.
    read.push((WRITE_BLOCK.to_owned(), "true".to_owned()));
    if let Some(leader) = released.following {
        // ALLOC: one setting more on a follower's create.
        read.push((follower.to_owned(), leader.to_owned()));
    }
    read.sort_unstable_by(|a, b| a.0.cmp(&b.0));
}

#[cfg(test)]
#[path = "released_tests.rs"]
mod tests;
