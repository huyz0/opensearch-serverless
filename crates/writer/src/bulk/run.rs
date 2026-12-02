//! A bulk request's slices planned and applied: each item checked, given an
//! id and a shard, the items grouped by shard in request order as
//! `BulkDispatch` groups them, each group applied where its shard lives,
//! and every item's outcome kept in request order.

use std::collections::HashMap;

use oss_cluster::routing::RoutingError;
use oss_rest::{Exception, Meta, RestError};

use crate::index::validation_failed;

use super::action::{Action, Kind};
use super::ids::IdGenerator;
use super::ingest::{Ingest, IngestError};
use super::reader::Op;
use super::response::{Item, ItemResult};
use super::target::{GroupJob, Owner, Planned, Target};
use super::update::Updates;
use super::validate;

mod update_item;

pub use super::info::IndexInfo;

/// A bulk request in progress.
pub struct Bulk<'t, T: Target> {
    target: &'t mut T,
    ids: &'t mut IdGenerator,
    ingest: Option<&'t mut dyn Ingest>,
    updates: Option<&'t mut dyn Updates>,
    /// The documents the slice in progress has addressed, by index and id.
    touched: Vec<(String, String)>,
    now_millis: u64,
    refresh: bool,
    items: Vec<Item>,
    /// The heap bytes the items hold beyond the list itself.
    items_held: usize,
    indexes: HashMap<String, Option<IndexInfo>>,
    /// The heap bytes the remembered indexes hold beyond the map itself.
    indexes_held: usize,
    written: Vec<(String, u32)>,
}

impl<'t, T: Target> Bulk<'t, T> {
    /// A request over `target`, giving ids from `ids` at `now_millis`, and
    /// refreshing the shards it wrote when `refresh` (`?refresh=true`).
    pub fn new(
        target: &'t mut T,
        ids: &'t mut IdGenerator,
        now_millis: u64,
        refresh: bool,
    ) -> Self {
        Self {
            target,
            ids,
            ingest: None,
            updates: None,
            // ALLOC: one entry an item of a slice.
            touched: Vec::new(),
            now_millis,
            refresh,
            // ALLOC: one item an operation; a few dozen bytes each, bounded by the body.
            items: Vec::new(),
            items_held: 0,
            // ALLOC: one entry an index the request names.
            indexes: HashMap::new(),
            indexes_held: 0,
            // ALLOC: one entry a shard written.
            written: Vec::new(),
        }
    }

    /// Runs the pipelines items name through `ingest`. Without one, an item
    /// naming a pipeline fails as the shell does when it has none.
    #[must_use]
    pub fn with_ingest(mut self, ingest: &'t mut dyn Ingest) -> Self {
        self.ingest = Some(ingest);
        self
    }

    /// Resolves the `update` items through `updates`. Without one, an update
    /// item fails as the shell does when it cannot read the document.
    #[must_use]
    pub fn with_updates(mut self, updates: &'t mut dyn Updates) -> Self {
        self.updates = Some(updates);
        self
    }

    /// Checks, plans and applies one slice of the body's operations.
    ///
    /// # Errors
    ///
    /// `action_request_validation_exception` for the whole request when
    /// the first slice holds an item that fails `BulkRequest.validate`, as
    /// the Java refuses the request; in a later slice, after others were
    /// applied, such an item fails alone.
    pub fn slice(&mut self, ops: &[Op]) -> Result<(), RestError> {
        let first = self.items.is_empty();
        if first {
            let errors = validate::errors(ops);
            if !errors.is_empty() {
                return Err(validation(&errors));
            }
        }
        let base = self.items.len();
        self.touched.clear();
        // ALLOC: an id for each operation of the slice.
        let mut ids: Vec<String> = Vec::with_capacity(ops.len());
        // Groups in the order their first item comes: (index, shard) and the
        // items' slice positions.
        // ALLOC: one group a shard the slice writes, one entry an operation.
        let mut groups: Vec<((String, u32), Vec<usize>)> = Vec::new();
        // The operations a pipeline rewrote, by position in the slice.
        // ALLOC: one slot an operation; empty unless the slice names a pipeline.
        let mut rewritten: Vec<Option<Op>> = Vec::new();
        for (n, op) in ops.iter().enumerate() {
            let mut source = None;
            let mut action = None;
            let (item, shard) = self.plan(op, first, &mut source, &mut action);
            if source.is_some() || action.is_some() {
                rewritten.resize_with(ops.len(), || None);
                if let Some(slot) = rewritten.get_mut(n) {
                    *slot = Some(Op {
                        // ALLOC: the rewritten operation; the action is cloned with its source.
                        action: action.unwrap_or_else(|| op.action.clone()),
                        source: source.unwrap_or_else(|| op.source.clone()),
                    });
                }
            }
            if let Some(key) = shard {
                let at = ids.len();
                match groups.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, members)) => members.push(at),
                    // ALLOC: one group a shard the slice writes.
                    None => groups.push((key, vec![at])),
                }
            }
            ids.push(item.id.clone());
            self.items.push(item);
        }
        // ALLOC: one entry a shard the slice writes.
        let mut prepared: Vec<(String, u32, IndexInfo, Owner, Vec<Planned<'_>>)> =
            Vec::with_capacity(groups.len());
        for ((name, shard), members) in groups {
            let Some(Some(info)) = self.indexes.get(&name).cloned() else {
                continue;
            };
            // ALLOC: one entry an item of the group.
            let group: Vec<Planned<'_>> = members
                .iter()
                .filter_map(|&at| {
                    Some(Planned {
                        position: base.saturating_add(at),
                        op: rewritten
                            .get(at)
                            .and_then(Option::as_ref)
                            .or_else(|| ops.get(at))?,
                        id: ids.get(at)?.as_str(),
                    })
                })
                // ALLOC: one entry an item of the group.
                .collect();
            let owner = self.target.owner(&info, shard);
            prepared.push((name, shard, info, owner, group));
        }
        // ALLOC: one job a group of the slice.
        let jobs: Vec<GroupJob<'_>> = prepared
            .iter()
            .map(|(_, shard, info, owner, group)| GroupJob {
                index: info,
                shard: *shard,
                owner: owner.clone(),
                group,
            })
            // ALLOC: as above.
            .collect();
        let answers = self.target.dispatch(&jobs);
        drop(jobs);
        for ((name, shard, _, _, group), results) in prepared.into_iter().zip(answers) {
            let mut wrote = false;
            for (p, result) in group.iter().zip(results) {
                wrote |= matches!(result, ItemResult::Written { .. });
                if let Some(item) = self.items.get_mut(p.position) {
                    item.result = result;
                }
            }
            if wrote && !self.written.contains(&(name.clone(), shard)) {
                self.written.push((name, shard));
            }
        }
        let added: usize = self
            .items
            .get(base..)
            .unwrap_or_default()
            .iter()
            .map(Item::held_bytes)
            .sum();
        self.items_held = self.items_held.saturating_add(added);
        Ok(())
    }

    /// Whether any item has been answered: once one has, its write may
    /// already be applied, so refusing the whole request would hide it.
    pub fn applied_any(&self) -> bool {
        !self.items.is_empty()
    }

    /// [`Bulk::items_bytes`] once `more` items are added: the list grown to
    /// hold them, as a `Vec` grows, before their texts exist.
    pub fn items_bytes_with(&self, more: usize) -> usize {
        let len = self.items.len().saturating_add(more);
        let capacity = if len <= self.items.capacity() {
            self.items.capacity()
        } else {
            len.max(self.items.capacity().saturating_mul(2))
        };
        capacity
            .saturating_mul(std::mem::size_of::<Item>())
            .saturating_add(self.items_held)
            .saturating_add(self.indexes_bytes())
    }

    /// About how many bytes the indexes the request named are remembered at.
    /// About how many bytes the indexes the request named are remembered at:
    /// the map's table (a slot an entry, a control byte a slot and one group
    /// of control bytes more) and the names and texts the entries hold.
    pub fn indexes_bytes(&self) -> usize {
        let entry = std::mem::size_of::<(String, Option<IndexInfo>)>();
        table_bytes(self.indexes.capacity(), entry).saturating_add(self.indexes_held)
    }

    /// About how many bytes the items answered so far hold, the list's
    /// capacity and the indexes named included: what the request keeps until
    /// it answers.
    pub fn items_bytes(&self) -> usize {
        self.items
            .capacity()
            .saturating_mul(std::mem::size_of::<Item>())
            .saturating_add(self.items_held)
            .saturating_add(self.indexes_bytes())
    }

    /// Refreshes the shards written when the request asked, and answers its
    /// items in request order.
    ///
    /// # Errors
    ///
    /// The validation refusal for a body with no operation, or a refresh
    /// that failed.
    pub fn finish(mut self) -> Result<Vec<Item>, RestError> {
        if self.items.is_empty() {
            return Err(validation(&validate::errors(&[])));
        }
        if self.refresh {
            for (name, shard) in &self.written {
                if let Some(Some(info)) = self.indexes.get(name) {
                    self.target.refresh(info, *shard).map_err(|e| {
                        RestError::exception(
                            500,
                            Exception::new("refresh_failed_engine_exception", e),
                        )
                    })?;
                }
            }
            for item in &mut self.items {
                if let ItemResult::Written { forced_refresh, .. } = &mut item.result {
                    *forced_refresh = true;
                }
            }
        }
        Ok(self.items)
    }

    /// The item for `op` before it is applied, and the shard it goes to
    /// when it passed every check; a failing item carries its failure.
    ///
    /// `source` is set to the document a pipeline made of the item's, and
    /// `rewrite` to the write an update item became.
    fn plan(
        &mut self,
        op: &Op,
        first: bool,
        source: &mut Option<Vec<u8>>,
        rewrite: &mut Option<Action>,
    ) -> (Item, Option<(String, u32)>) {
        let a = &op.action;
        let action = if a.kind == Kind::Index && a.create {
            "create"
        } else {
            a.kind.name()
        };
        let index = a.index.clone().unwrap_or_default();
        let id = match (&a.id, a.kind) {
            (Some(id), _) => id.clone(),
            (None, Kind::Index | Kind::Create) => self.ids.next(self.now_millis),
            // ALLOC: none; an empty string does not allocate.
            (None, _) => String::new(),
        };
        let fail = |status: u16, error: Exception| ItemResult::Failed { status, error };
        let mut item = Item {
            action,
            index,
            id,
            result: fail(
                500,
                Exception::new("illegal_state_exception", "not applied"),
            ),
        };
        if !first {
            // ALLOC: the item's failed checks; an item that failed.
            let mut errors = Vec::new();
            validate::op_errors(op, &mut errors);
            if !errors.is_empty() {
                item.result = fail(
                    400,
                    Exception::new(
                        "action_request_validation_exception",
                        validation_failed(&errors),
                    ),
                );
                return (item, None);
            }
        }
        if a.id.as_deref() == Some("") && a.kind != Kind::Delete {
            item.result = fail(
                400,
                Exception::new(
                    "illegal_argument_exception",
                    "if _id is specified it must not be empty",
                ),
            );
            return (item, None);
        }
        let info = match self.indexes.get(&item.index) {
            Some(known) => known.clone(),
            None => {
                let found = self.target.index(&item.index);
                let info = found.as_ref().map_or(0, IndexInfo::held_bytes);
                self.indexes_held = self
                    .indexes_held
                    .saturating_add(item.index.len())
                    .saturating_add(info);
                self.indexes.insert(item.index.clone(), found.clone());
                found
            }
        };
        let Some(info) = info else {
            let reason = if a.require_alias {
                // ALLOC: error path; one message.
                format!(
                    "no such index [{0}] and [require_alias] request flag is [true] and [{0}] is not an alias",
                    item.index
                )
            } else {
                // ALLOC: error path; one message.
                format!("no such index [{}]", item.index)
            };
            let mut e = Exception::new("index_not_found_exception", reason)
                .with_meta("index", Meta::Str(item.index.clone()));
            if !a.require_alias {
                e = e
                    .with_meta("resource.id", Meta::Str(item.index.clone()))
                    .with_meta("resource.type", Meta::Str("index_expression".into()));
            }
            item.result = fail(404, e.with_meta("index_uuid", Meta::Str("_na_".into())));
            return (item, None);
        };
        if a.require_alias {
            item.result = fail(
                404,
                Exception::new(
                    "index_not_found_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "no such index [{0}] and [require_alias] request flag is [true] and [{0}] is not an alias",
                        item.index
                    ),
                )
                .with_meta("index", Meta::Str(item.index.clone()))
                .with_meta("index_uuid", Meta::Str("_na_".into())),
            );
            return (item, None);
        }
        if let Some(e) = info.write_block.refusal(&a.kind, &info.name) {
            item.result = fail(403, e);
            return (item, None);
        }
        let runs = matches!(a.kind, Kind::Index | Kind::Create);
        let first = a
            .pipeline
            .as_deref()
            .or(info.default_pipeline.as_deref())
            .filter(|p| *p != "_none");
        let last = info.final_pipeline.as_deref().filter(|p| *p != "_none");
        for p in [first, last].into_iter().flatten() {
            let current = source.as_deref().unwrap_or(&op.source);
            let outcome = match self.ingest.as_deref_mut() {
                Some(ingest) if runs => Some(ingest.run(p, current)),
                Some(_) => None,
                None => Some(Err(IngestError::Missing)),
            };
            match outcome {
                Some(Ok(made)) => *source = Some(made),
                Some(Err(e)) => {
                    item.result = match e {
                        IngestError::Missing => fail(
                            400,
                            Exception::new(
                                "illegal_argument_exception",
                                // ALLOC: error path; one message.
                                format!("pipeline with id [{p}] does not exist"),
                            ),
                        ),
                        IngestError::Failed(reason) => {
                            fail(400, Exception::new("illegal_argument_exception", reason))
                        }
                        IngestError::Unavailable(reason) => {
                            fail(500, Exception::new("illegal_state_exception", reason))
                        }
                    };
                    return (item, None);
                }
                None => {}
            }
        }
        let routed = if a.routing.is_none() && info.routing_required {
            Err(RoutingError::RoutingMissing)
        } else {
            info.routing()
                .and_then(|r| r.shard_for(&item.id, a.routing.as_deref()))
        };
        match routed {
            Ok(shard) => {
                if !self.settle_update(&info, shard, op, &mut item, source, rewrite) {
                    return (item, None);
                }
                let key = (info.name.clone(), shard);
                (item, Some(key))
            }
            Err(_) => {
                item.result = fail(
                    400,
                    Exception::new(
                        "routing_missing_exception",
                        // ALLOC: error path; one message.
                        format!("routing is required for [{}]/[{}]", item.index, item.id),
                    )
                    .with_meta("index", Meta::Str(item.index.clone()))
                    .with_meta("index_uuid", Meta::Str(info.uuid.clone())),
                );
                (item, None)
            }
        }
    }
}

/// The request's validation refusal.
fn validation(errors: &[String]) -> RestError {
    RestError::exception(
        400,
        Exception::new(
            "action_request_validation_exception",
            validation_failed(errors),
        ),
    )
}

/// The bytes a hash table of `capacity` entries of `entry` bytes allocates:
/// its buckets, a power of two it fills to seven eighths (all but one below
/// eight), each a slot and a control byte, and one group of 16 control bytes
/// more.
fn table_bytes(capacity: usize, entry: usize) -> usize {
    if capacity == 0 {
        return 0;
    }
    let buckets = if capacity < 8 {
        capacity.saturating_add(1).next_power_of_two()
    } else {
        (capacity.saturating_mul(8) / 7).next_power_of_two()
    };
    buckets
        .saturating_mul(entry.saturating_add(1))
        .saturating_add(16)
}

#[cfg(test)]
mod tests {
    use super::table_bytes;

    #[test]
    fn a_table_is_its_buckets_each_a_slot_and_a_control_byte_and_one_group_more() {
        assert_eq!(table_bytes(0, 10), 0);
        // Below eight buckets all but one are filled; above, seven eighths.
        assert_eq!(table_bytes(3, 10), 4 * 11 + 16);
        assert_eq!(table_bytes(7, 10), 8 * 11 + 16);
        assert_eq!(table_bytes(14, 10), 16 * 11 + 16);
        assert_eq!(table_bytes(224, 10), 256 * 11 + 16);
    }
}
