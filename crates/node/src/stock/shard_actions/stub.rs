//! A stand-in for the serverless engines: one shard copy held, documents
//! kept in memory with the writer's rules for ids, conditions and creates,
//! and every request it was asked recorded.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "a test counts a few sequence numbers"
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use oss_stock_wire::shard::ShardId;
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::search_shard::Source;
use oss_transport::actions::write::{BulkOutcome, BulkRequest, BulkResponse, UNASSIGNED_SEQ_NO};
use oss_transport::exception::RemoteException;

use super::{Copy, Row, SearchAsk, Searched, Shards, Top};

/// The writer's primary term the stub answers with, not the stock one.
pub(super) const ENGINE_TERM: i64 = 7;

#[derive(Clone)]
struct Doc {
    source: String,
    routing: Option<String>,
    seq_no: i64,
    version: i64,
}

#[derive(Default)]
struct Inner {
    docs: BTreeMap<String, Doc>,
    seq_no: i64,
    bulks: Vec<BulkRequest<'static>>,
    gets: Vec<GetRequest>,
    /// Answer one outcome fewer than asked.
    short: bool,
    /// Fail every get with this.
    get_error: Option<RemoteException>,
    searches: Vec<(Source, i64)>,
    /// The sort of each search the engine ran, in order.
    sorts: Vec<Vec<oss_transport::actions::search_shard::hit_options::Sort>>,
    /// The bytes each search result says it holds, when set.
    result_bytes: Option<usize>,
    /// The top each search answers in place of its own, when set.
    top: Option<Top>,
    /// Answer one row fewer than asked.
    short_rows: bool,
    /// The aggregation results each search answers.
    aggregations: Vec<oss_reader::aggs::partial::Partial>,
    /// The shards refreshed, in order.
    refreshes: Vec<ShardId>,
}

/// A search's result: every document, best first by a falling score.
pub(super) struct Found {
    top: Top,
    rows: Vec<Row>,
    bytes: usize,
    short: bool,
}

impl Searched for Found {
    fn top(&self) -> &Top {
        &self.top
    }

    fn rows(&self, positions: &[usize]) -> Result<Vec<Row>, RemoteException> {
        let mut rows: Vec<Row> = positions.iter().map(|at| self.rows[*at].clone()).collect();
        if self.short {
            rows.pop();
        }
        Ok(rows)
    }

    fn bytes(&self) -> usize {
        self.bytes
    }
}

/// One copy of shard `index`/`id`, held as `copy`.
pub(super) struct Stub {
    index: String,
    uuid: String,
    shard: i32,
    copy: Copy,
    inner: Mutex<Inner>,
}

impl Stub {
    pub(super) fn new(index: &str, uuid: &str, shard: i32, copy: Copy) -> Self {
        Self {
            index: index.to_owned(),
            uuid: uuid.to_owned(),
            shard,
            copy,
            inner: Mutex::new(Inner::default()),
        }
    }

    /// Puts a document as if written before.
    pub(super) fn put(&self, id: &str, source: &str, routing: Option<&str>) {
        let mut inner = self.inner.lock().unwrap();
        inner.seq_no += 1;
        let seq_no = inner.seq_no;
        inner.docs.insert(
            id.to_owned(),
            Doc {
                source: source.to_owned(),
                routing: routing.map(str::to_owned),
                seq_no,
                version: 1,
            },
        );
    }

    /// Makes the writer answer one outcome fewer than it was sent.
    pub(super) fn answer_short(&self) {
        self.inner.lock().unwrap().short = true;
    }

    /// Makes every get fail with `error`.
    pub(super) fn fail_gets(&self, error: RemoteException) {
        self.inner.lock().unwrap().get_error = Some(error);
    }

    /// Makes every search result say it holds `bytes`.
    pub(super) fn result_bytes(&self, bytes: usize) {
        self.inner.lock().unwrap().result_bytes = Some(bytes);
    }

    /// Makes every search answer `top`, whatever it found.
    pub(super) fn answer_top(&self, top: Top) {
        self.inner.lock().unwrap().top = Some(top);
    }

    /// Makes every search answer `parts` as its aggregations.
    pub(super) fn answer_aggs(&self, parts: Vec<oss_reader::aggs::partial::Partial>) {
        self.inner.lock().unwrap().aggregations = parts;
    }

    /// Makes every fetch answer one row fewer than asked.
    pub(super) fn answer_short_rows(&self) {
        self.inner.lock().unwrap().short_rows = true;
    }

    /// The searches the reader was asked for, with their `now`.
    pub(super) fn searches(&self) -> Vec<(Source, i64)> {
        self.inner.lock().unwrap().searches.clone()
    }

    /// The sort of each search the engine ran, in order.
    pub(super) fn sorts(
        &self,
    ) -> Vec<Vec<oss_transport::actions::search_shard::hit_options::Sort>> {
        self.inner.lock().unwrap().sorts.clone()
    }

    /// The shards the engine was asked to refresh.
    pub(super) fn refreshes(&self) -> Vec<ShardId> {
        self.inner.lock().unwrap().refreshes.clone()
    }

    /// The bulks the writer was asked to apply.
    pub(super) fn bulks(&self) -> Vec<BulkRequest<'static>> {
        self.inner.lock().unwrap().bulks.clone()
    }

    /// The reads it was asked for.
    pub(super) fn gets(&self) -> Vec<GetRequest> {
        self.inner.lock().unwrap().gets.clone()
    }

    /// The document `id`'s source, if any.
    pub(super) fn source(&self, id: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap()
            .docs
            .get(id)
            .map(|d| d.source.clone())
    }

    fn mine(&self, index: &str, uuid: Option<&str>, shard: i32) -> Result<(), RemoteException> {
        if index == self.index && uuid == Some(self.uuid.as_str()) && shard == self.shard {
            Ok(())
        } else {
            Err(RemoteException::rejected("not this stub's shard"))
        }
    }
}

impl Shards for Stub {
    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        self.inner.lock().unwrap().refreshes.push(shard.clone());
        Ok(())
    }

    fn copy(&self, shard: &ShardId) -> Option<Copy> {
        (shard.index.name == self.index && shard.index.uuid == self.uuid && shard.id == self.shard)
            .then(|| self.copy.clone())
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        self.mine(&request.index, request.index_uuid.as_deref(), request.shard)?;
        let request = request.into_owned();
        let mut inner = self.inner.lock().unwrap();
        let mut outcomes = Vec::new();
        for op in &request.operations {
            let current = inner.docs.get(&op.id).cloned();
            let lost = (op.require_absent && current.is_some())
                || (op.if_seq_no != UNASSIGNED_SEQ_NO
                    && current.as_ref().map(|d| d.seq_no) != Some(op.if_seq_no));
            if lost {
                outcomes.push(BulkOutcome {
                    id: op.id.clone(),
                    // The writer's words start as Java's.
                    failure: Some(format!(
                        "[{}]: version conflict, document already exists or seq_no differs",
                        op.id
                    )),
                    conflict: true,
                    deletion: op.deletion,
                    seq_no: UNASSIGNED_SEQ_NO,
                    ..BulkOutcome::default()
                });
                continue;
            }
            if op.source.contains("\"busy\"") {
                outcomes.push(BulkOutcome {
                    id: op.id.clone(),
                    failure: Some("mapping update in flight".to_owned()),
                    retryable: true,
                    seq_no: UNASSIGNED_SEQ_NO,
                    ..BulkOutcome::default()
                });
                continue;
            }
            if op.source.contains("\"down\"") {
                outcomes.push(BulkOutcome {
                    id: op.id.clone(),
                    failure: Some(crate::cluster_owner::wire_reason(
                        503,
                        "fewer than 3 zones hold quorum log replicas",
                    )),
                    seq_no: UNASSIGNED_SEQ_NO,
                    ..BulkOutcome::default()
                });
                continue;
            }
            if op.source.contains("\"unparsable\"") {
                outcomes.push(BulkOutcome {
                    id: op.id.clone(),
                    failure: Some("failed to parse field [unparsable]".to_owned()),
                    seq_no: UNASSIGNED_SEQ_NO,
                    ..BulkOutcome::default()
                });
                continue;
            }
            inner.seq_no += 1;
            let seq_no = inner.seq_no;
            let version = current.as_ref().map_or(1, |d| d.version + 1);
            if op.deletion {
                inner.docs.remove(&op.id);
            } else {
                inner.docs.insert(
                    op.id.clone(),
                    Doc {
                        source: op.source.to_string(),
                        routing: op.routing.clone(),
                        seq_no,
                        version,
                    },
                );
            }
            outcomes.push(BulkOutcome {
                id: op.id.clone(),
                failure: None,
                deletion: op.deletion,
                found: op.deletion && current.is_some(),
                created: !op.deletion && current.is_none(),
                seq_no,
                primary_term: ENGINE_TERM,
                version,
                ..BulkOutcome::default()
            });
        }
        if inner.short {
            outcomes.pop();
        }
        inner.bulks.push(request.clone());
        Ok(BulkResponse {
            owner_node_id: "stub".to_owned(),
            outcomes,
            refreshed: request.refresh,
        })
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        self.mine(&request.index, request.index_uuid.as_deref(), request.shard)?;
        let mut inner = self.inner.lock().unwrap();
        inner.gets.push(request.clone());
        if let Some(error) = &inner.get_error {
            return Err(error.clone());
        }
        Ok(match inner.docs.get(&request.id) {
            None => GetResponse {
                owner_node_id: "stub".to_owned(),
                id: request.id.clone(),
                found: false,
                seq_no: UNASSIGNED_SEQ_NO,
                version: -1,
                ..GetResponse::default()
            },
            Some(doc) => GetResponse {
                owner_node_id: "stub".to_owned(),
                id: request.id.clone(),
                found: true,
                source: Some(doc.source.clone()),
                seq_no: doc.seq_no,
                primary_term: ENGINE_TERM,
                version: doc.version,
                routing: doc.routing.clone(),
            },
        })
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        if self.copy(ask.shard).is_none() {
            return Err(RemoteException::rejected("not this stub's shard"));
        }
        let mut inner = self.inner.lock().unwrap();
        inner.searches.push((ask.source.clone(), ask.now_millis));
        inner.sorts.push(ask.sort.to_vec());
        let window = usize::try_from(ask.source.size).unwrap();
        let rows: Vec<Row> = inner
            .docs
            .iter()
            .take(window)
            .map(|(id, doc)| Row {
                id: id.clone(),
                source: doc.source.clone().into_bytes(),
                matched: Vec::new(),
                routing: doc.routing.clone(),
            })
            .collect();
        // A sorted search: one long key a sort key, each hit's value its
        // position, and no scores.
        let sorted = (!ask.sort.is_empty()).then(|| super::Sorted {
            fields: ask
                .sort
                .iter()
                .map(|_| oss_stock_wire::search::SortField {
                    field: Some("n".to_owned()),
                    sort_type: 5,
                    missing: oss_stock_wire::search::MissingValue::Value(
                        oss_stock_wire::GenericValue::Long(i64::MAX),
                    ),
                    reverse: false,
                })
                .collect(),
            formats: ask
                .sort
                .iter()
                .map(|_| oss_stock_wire::DocValueFormat::Raw)
                .collect(),
            values: (0..rows.len())
                .map(|i| {
                    ask.sort
                        .iter()
                        .map(|_| oss_stock_wire::search::SortValue::Long(i as i64))
                        .collect()
                })
                .collect(),
        });
        let scores: Vec<f32> = (0..rows.len())
            .map(|i| {
                if sorted.is_some() {
                    f32::NAN
                } else {
                    2.0 - i as f32 / 8.0
                }
            })
            .collect();
        let bytes = inner
            .result_bytes
            .unwrap_or_else(|| rows.iter().map(|r| r.source.len()).sum());
        let top = inner.top.clone().unwrap_or(Top {
            total: inner.docs.len() as u64,
            exact: true,
            max_score: scores.first().copied().filter(|s| !s.is_nan()),
            scores,
            timed_out: false,
            terminated_early: None,
            aggregations: inner.aggregations.clone(),
            sorted,
        });
        Ok(Arc::new(Found {
            top,
            rows,
            bytes,
            short: inner.short_rows,
        }))
    }
}
