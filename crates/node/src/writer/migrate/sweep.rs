//! The sweep of a resumed migration (docs/specs/index-migration AC-7): once
//! every source shard is copied again from its commit, the target may still
//! hold documents the source deleted, or that left the subset, while no run
//! was reading the source's writes. The sweep pages every target shard in
//! `_id` order, looks each document up in its source shard, and deletes in
//! the target the ones the source no longer holds in the subset.
//!
//! A delete for a document the source no longer holds carries the target
//! document's own version as `external_gte`, so any later write of that id
//! by the tail, at a higher version, still lands; one for a document that
//! left the subset is planned from the source's state as the tail would.
//!
//! Requests scale with the target's documents, once a resume: a page is a
//! refresh and a read on the holder, never a list of the store.

use std::sync::Arc;
use std::time::Duration;

use oss_transport::actions::migrate::{IdsRequest, IdsResponse, PageDoc};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};
use oss_writer::bulk::{IndexInfo, Kind as OpKind, Op, Owner};

use super::super::{WriterRole, lock};
use super::plan::{Change, plan};
use super::shard::ShardJob;
use super::sink::Sink;

/// The most documents of one page of a target shard.
pub const PAGE_DOCS: u32 = 1_000;

/// How long one page may take, at a holder on another node.
const PAGE_WAIT: Duration = Duration::from_secs(30);

impl WriterRole {
    /// At most `max` live documents of `shard` of `index`, which this node
    /// owns, after the id `after`, in `_id` order, read after a refresh
    /// that publishes nothing; the shard is opened if it is not open.
    ///
    /// # Errors
    ///
    /// The shard is not this node's, or its open, refresh or read failed.
    pub fn migrate_ids_here(
        &self,
        index: &IndexInfo,
        shard: u32,
        after: Option<&str>,
        max: u32,
    ) -> Result<Vec<PageDoc>, String> {
        if !matches!(self.owner(index, shard), Owner::Local) {
            // ALLOC: error path; one message.
            return Err(format!("[{}][{shard}] is not held here", index.name));
        }
        let after = after
            .map(oss_doc::lucene::uid)
            .transpose()
            .map_err(|e| e.to_string())?;
        let slot = self.slot_or_open(index, shard).map_err(|e| e.to_string())?;
        let mut held = lock(&slot);
        if held.released() || held.failed() || held.asleep() || held.moved_to().is_some() {
            // ALLOC: error path; one message.
            return Err(format!("[{}][{shard}] was let go", index.name));
        }
        let page = held.ids_now(after.as_deref(), usize::try_from(max).unwrap_or(usize::MAX))?;
        drop(held);
        page.into_iter()
            .map(|doc| {
                let id = oss_doc::lucene::decode_id(&doc.uid)
                    // ALLOC: error path; one message.
                    .ok_or_else(|| {
                        format!("[{}][{shard}] holds an id that does not decode", index.name)
                    })?;
                Ok(PageDoc {
                    id,
                    routing: doc.routing,
                    version: doc.version,
                })
            })
            .collect()
    }

    /// A page of `shard` of `index` where it is held.
    fn ids_page(
        &self,
        index: &IndexInfo,
        shard: u32,
        after: Option<&str>,
    ) -> Result<Vec<PageDoc>, String> {
        match self.owner(index, shard) {
            Owner::Local => self.migrate_ids_here(index, shard, after, PAGE_DOCS),
            Owner::Node(node) => self
                .routes
                .ids_remote(&node, index, shard, after, PAGE_DOCS, PAGE_WAIT),
        }
    }

    /// Sweeps `target`: every document the source, whose shards `jobs`
    /// name and this node holds, no longer holds in the subset is deleted
    /// through `sink`. The documents deleted.
    ///
    /// # Errors
    ///
    /// A target shard not paged, a source shard not read, or the target
    /// refusing a delete.
    pub fn migrate_sweep(
        &self,
        target: &IndexInfo,
        jobs: &[ShardJob<'_>],
        sink: &mut dyn Sink,
    ) -> Result<u64, String> {
        let Some(first) = jobs.first() else {
            return Ok(0);
        };
        let source = first.index;
        let routing = source.routing().map_err(|e| e.to_string())?;
        let mut deleted = 0u64;
        for shard in 0..target.shards {
            let mut after: Option<String> = None;
            loop {
                let page = self.ids_page(target, shard, after.as_deref())?;
                let Some(last) = page.last() else {
                    break;
                };
                after = Some(last.id.clone());
                let full = page.len() >= usize::try_from(PAGE_DOCS).unwrap_or(usize::MAX);
                // ALLOC: the page's deletes, at most PAGE_DOCS.
                let mut ops: Vec<Op> = Vec::new();
                for doc in &page {
                    let at = routing
                        .shard_for(&doc.id, doc.routing.as_deref())
                        .map_err(|e| e.to_string())?;
                    let job = jobs
                        .iter()
                        .find(|j| j.shard == at)
                        // ALLOC: error path; one message.
                        .ok_or_else(|| format!("[{}] routes to no source shard", doc.id))?;
                    if let Some(op) = self.sweep_one(job, doc)? {
                        ops.push(op);
                    }
                }
                for chunk in ops.chunks(first.bulk.0.max(1)) {
                    sink.write(chunk)?;
                    deleted = deleted.saturating_add(u64::try_from(chunk.len()).unwrap_or(0));
                }
                if !full {
                    break;
                }
            }
        }
        Ok(deleted)
    }

    /// The delete target document `doc` needs, if its source shard no
    /// longer holds it in the subset.
    fn sweep_one(&self, job: &ShardJob<'_>, doc: &PageDoc) -> Result<Option<Op>, String> {
        let fetched = self.get(job.index, job.shard, &doc.id, true)?;
        let op = match &fetched {
            None => plan(
                &Change {
                    id: &doc.id,
                    routing: doc.routing.as_deref(),
                    source: None,
                    // Planned at the target's own version.
                    seq_no: doc.version.saturating_sub(1).max(0),
                },
                job.subset,
                job.kinds,
                job.target,
            )?,
            Some(now) => {
                let source = std::str::from_utf8(&now.source)
                    // ALLOC: error path; one message.
                    .map_err(|_| format!("[{}] has a source that is not UTF-8", doc.id))?;
                plan(
                    &Change {
                        id: &doc.id,
                        routing: now.routing.as_deref(),
                        source: Some(source),
                        seq_no: now.seq_no,
                    },
                    job.subset,
                    job.kinds,
                    job.target,
                )?
            }
        };
        Ok((op.action.kind == OpKind::Delete).then_some(op))
    }
}

/// Answers a resumed migration's page of a target shard this node holds.
pub struct IdsHandler {
    role: Arc<WriterRole>,
}

impl IdsHandler {
    /// A handler paging shards held by `role`.
    #[must_use]
    pub fn new(role: Arc<WriterRole>) -> Self {
        Self { role }
    }

    /// The answer to `ask`.
    #[must_use]
    pub fn answer(&self, ask: &IdsRequest) -> IdsResponse {
        let shard = &ask.shard;
        let Ok(number) = u32::try_from(shard.shard) else {
            return IdsResponse::Refused("a negative shard".to_owned());
        };
        let index = match self.role.index_info(&shard.index_name) {
            Some(index) if index.uuid == shard.index_uuid => index,
            _ => {
                // ALLOC: error path; one message.
                return IdsResponse::Refused(format!(
                    "no index [{}] of uuid [{}] here",
                    shard.index_name, shard.index_uuid
                ));
            }
        };
        let max = ask.max.min(PAGE_DOCS);
        match self
            .role
            .migrate_ids_here(&index, number, ask.after.as_deref(), max)
        {
            Ok(page) => IdsResponse::Page(page),
            Err(why) => IdsResponse::Refused(why),
        }
    }
}

impl Handler for IdsHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let ask = IdsRequest::read(&mut Input::new(request.message)).map_err(|e| {
            // ALLOC: error path; one message.
            RemoteException::status(&format!("bad ids request: {e}"), "BAD_REQUEST")
        })?;
        self.answer(&ask).write(out).map_err(|_| {
            RemoteException::status(
                "the page could not be written: past the wire's size",
                "INTERNAL_SERVER_ERROR",
            )
        })
    }
}
