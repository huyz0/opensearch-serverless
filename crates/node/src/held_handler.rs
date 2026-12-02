//! What a writer does when a reader names the shards it has open
//! (`internal:serverless/commit/held`): counts the reader as having each one
//! open, so the shard's next commits are pushed to it, and, unless the reader
//! asks for none, answers the commit each held shard last published, from
//! memory.
//!
//! A shard this node does not hold is counted all the same: the reader
//! names the node placement routes the shard's writes to, which takes a
//! shard no node holds with its next write, and its first commit then
//! reaches the reader.
//!
//! The answer also says where each shard is: held here, held by a node this
//! node knows from memory (it handed or steered the shard there, or a write
//! here found the head naming it), or not known. A reader told of another
//! node tells that node instead: a shard held off its placement (it stayed
//! with its holder after a join, or was steered) is otherwise never told of
//! the readers that open it later.

use std::sync::Arc;

use oss_transport::actions::held::{HeldRequest, HeldResponse, Place};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use crate::push_sender::HoldsReaders;
use crate::writer::WriterRole;

/// The most commit bytes one answer carries; past it a held shard's entry
/// is empty, and the reader hears of the shard's next commit.
pub const MAX_ANSWER_BYTES: usize = 8 << 20;

/// Where the newest commits come from: the writer role, or a fake.
pub trait NewestCommits: Send + Sync {
    /// The commit the shard last published, if it is held here and has.
    fn newest(&self, index_uuid: &str, shard: u32) -> Option<Arc<[u8]>>;

    /// Where the shard is, as this node knows from memory.
    fn place(&self, index_uuid: &str, shard: u32) -> Place;
}

impl NewestCommits for WriterRole {
    fn newest(&self, index_uuid: &str, shard: u32) -> Option<Arc<[u8]>> {
        self.newest_commit(index_uuid, shard)
    }

    fn place(&self, index_uuid: &str, shard: u32) -> Place {
        self.place_of(index_uuid, shard)
    }
}

/// Answers `internal:serverless/commit/held` on a writer.
pub struct HeldHandler {
    commits: Arc<dyn NewestCommits>,
    readers: Arc<dyn HoldsReaders>,
    self_id: String,
}

impl HeldHandler {
    /// A handler answering from `commits`, keeping readers in `readers`,
    /// on the node `self_id`.
    pub fn new(
        commits: Arc<dyn NewestCommits>,
        readers: Arc<dyn HoldsReaders>,
        self_id: &str,
    ) -> Self {
        Self {
            commits,
            readers,
            // ALLOC: one id a node.
            self_id: self_id.to_owned(),
        }
    }

    /// The answer to `request`, keeping its reader for each shard.
    pub fn answer(&self, request: &HeldRequest) -> HeldResponse {
        let mut room = MAX_ANSWER_BYTES;
        // ALLOC: one entry a shard named, at most MAX_HELD_SHARDS.
        let mut commits = Vec::with_capacity(request.shards.len());
        // ALLOC: one entry a shard named, at most MAX_HELD_SHARDS.
        let mut places = Vec::with_capacity(request.shards.len());
        for shard in &request.shards {
            let Ok(number) = u32::try_from(shard.shard) else {
                commits.push(None);
                places.push(Place::Unknown);
                continue;
            };
            places.push(self.commits.place(&shard.index_uuid, number));
            // The readers another writer named: they told it they have the
            // shard open, and it learned this node holds the shard.
            for reader in &request.readers {
                if *reader != self.self_id {
                    self.readers.holds(&shard.index_name, number, reader);
                }
            }
            // This node's own reader takes its writer's commits directly. A
            // request naming other readers comes from a writer, not from a
            // reader that has the shard open.
            if request.from != self.self_id && request.readers.is_empty() {
                if request.commits {
                    self.readers.holds(&shard.index_name, number, &request.from);
                } else {
                    self.readers
                        .reminds(&shard.index_name, number, &request.from);
                }
            }
            let commit = request
                .commits
                .then(|| self.commits.newest(&shard.index_uuid, number))
                .flatten()
                .filter(|c| c.len() <= room);
            if let Some(c) = &commit {
                room = room.saturating_sub(c.len());
            }
            // ALLOC: one commit copy a held shard, at most MAX_ANSWER_BYTES in all.
            commits.push(commit.map(|c| c.to_vec()));
        }
        HeldResponse { commits, places }
    }
}

impl Handler for HeldHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let held = HeldRequest::read(&mut Input::new(request.message))
            .map_err(|_| RemoteException::status("malformed held-shards request", "BAD_REQUEST"))?;
        self.answer(&held)
            .write(out)
            .map_err(|_| RemoteException::status("held-shards answer", "INTERNAL_SERVER_ERROR"))
    }
}

#[cfg(test)]
mod tests;
