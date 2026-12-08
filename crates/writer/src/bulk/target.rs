//! Where a bulk's groups go: the target trait a node implements, and the
//! shapes it is handed.

use oss_rest::Exception;

use crate::index::{Refused, Written};

use super::reader::Op;
use super::response::{ItemResult, item_result};
use super::run::IndexInfo;

/// Who applies a shard's group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owner {
    /// This node.
    Local,
    /// Another node, by id.
    Node(String),
}

/// One item bound for a shard, with its place in the request.
#[derive(Clone, Copy, Debug)]
pub struct Planned<'o> {
    /// Its position in the request.
    pub position: usize,
    /// The operation.
    pub op: &'o Op,
    /// Its id, generated when the action gave none.
    pub id: &'o str,
}

/// One shard's group of a slice, and where it is applied.
pub struct GroupJob<'a> {
    /// The index.
    pub index: &'a IndexInfo,
    /// The shard.
    pub shard: u32,
    /// Who owns the shard.
    pub owner: Owner,
    /// The group's items, in request order.
    pub group: &'a [Planned<'a>],
}

/// What a document API asks of the name it is given: an alias resolves to
/// its write index for a write, and to its only index for a read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// An index, create, update or delete.
    Write,
    /// A get.
    Read,
}

/// Where a bulk's items go: the indexes, their owners and their shards.
pub trait Target {
    /// The index called `name`, if there is one.
    fn index(&mut self, name: &str) -> Option<IndexInfo>;

    /// The index a write naming `name` goes to: the index itself, or the
    /// write index of an alias, whose name differs from `name`.
    ///
    /// # Errors
    ///
    /// An alias that names no write index.
    fn resolve(&mut self, name: &str) -> Result<Option<IndexInfo>, Exception> {
        Ok(self.index(name))
    }

    /// Makes the index `name`, which a write named and no index or alias
    /// answers to, when this node's rules let a write do so: whether it did.
    /// An index that is made is then looked up again.
    ///
    /// # Errors
    ///
    /// The create's refusal, as a status and an exception, which fails the item.
    fn auto_create(&mut self, name: &str) -> Result<bool, (u16, Exception)> {
        let _ = name;
        Ok(false)
    }

    /// Who owns `shard` of `index`.
    fn owner(&mut self, index: &IndexInfo, shard: u32) -> Owner;

    /// Applies one item to a shard this node owns.
    ///
    /// # Errors
    ///
    /// The engine's refusal, which fails that item alone.
    fn apply(
        &mut self,
        index: &IndexInfo,
        shard: u32,
        item: &Planned<'_>,
    ) -> Result<Written, Refused>;

    /// Applies a group of items to a shard this node owns and answers each
    /// item's outcome in the group's order. The default applies them one at
    /// a time; a target that makes writes durable overrides it to do that
    /// once for the group.
    fn apply_group(
        &mut self,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult> {
        group
            .iter()
            .map(|p| item_result(self.apply(index, shard, p), index, shard))
            // ALLOC: one result an item of the group.
            .collect()
    }

    /// Applies every group of a slice, answering each group's outcomes in
    /// the order the jobs came. The default runs them one after another; a
    /// target whose groups each wait on a durable write overrides it to
    /// have them wait together, so a slice over many shards waits once.
    fn dispatch(&mut self, jobs: &[GroupJob<'_>]) -> Vec<Vec<ItemResult>> {
        jobs.iter()
            .map(|job| match &job.owner {
                Owner::Local => self.apply_group(job.index, job.shard, job.group),
                Owner::Node(node) => self.forward(node, job.index, job.shard, job.group),
            })
            // ALLOC: one answer a group of the slice.
            .collect()
    }

    /// Refreshes a shard this node owns.
    ///
    /// # Errors
    ///
    /// The engine's, which fails the request.
    fn refresh(&mut self, index: &IndexInfo, shard: u32) -> Result<(), String>;

    /// Sends a group to the node that owns its shard, once, and answers each
    /// item's outcome in the group's order.
    fn forward(
        &mut self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult>;
}
