//! `indices:data/read/get[s]` and `mget[shard][s]`: documents read through
//! the shard's serverless engine, by any copy held here.

use std::sync::Arc;

use oss_rest::filter_path::Filter;
use oss_stock_wire::common::FetchSource;
use oss_stock_wire::exception::WireException;
use oss_stock_wire::get::{
    Found, GetRequest, GetResult, MultiGetFailure, MultiGetShardItem, MultiGetShardRequest,
    MultiGetShardResponse,
};
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::{DocumentField, GenericValue};
use oss_transport::actions::read::GetRequest as EngineGet;
use oss_transport::actions::write::UNASSIGNED_SEQ_NO;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output, TaskId};

use super::{Shards, refuse};

/// `Versions.MATCH_ANY`.
const MATCH_ANY: i64 = -3;
/// `Versions.NOT_FOUND`.
const NOT_FOUND: i64 = -1;
/// `VersionType.INTERNAL`.
const INTERNAL: u8 = 0;

/// What one document read asks, from a get or a multi-get item.
pub(super) struct Ask<'a> {
    pub(super) id: &'a str,
    pub(super) stored_fields: Option<&'a [String]>,
    pub(super) version: i64,
    pub(super) version_type: u8,
    pub(super) fetch_source: Option<&'a FetchSource>,
    pub(super) realtime: bool,
}

/// Reads one document of `shard` as `ask` says, as stock's `ShardGetService`
/// answers it.
///
/// # Errors
///
/// What the engines do not serve, named; a version that does not match;
/// the engine's own refusal.
pub(super) fn read_one(
    shards: &dyn Shards,
    shard: &ShardId,
    ask: &Ask<'_>,
) -> Result<GetResult, RemoteException> {
    let fetch_whole = stored_fields_fetch_source(ask)?;
    if ask.version_type != INTERNAL {
        return Err(refuse::unsupported(format!(
            "[{}]: version_type [{}] is not served on a hybrid or ebs shard",
            ask.id, ask.version_type
        )));
    }
    let doc = shards.get(&EngineGet {
        parent: TaskId::EMPTY,
        // ALLOC: one index name, uuid and id a read.
        index: shard.index.name.clone(),
        // ALLOC: as above.
        index_uuid: Some(shard.index.uuid.clone()),
        shard: shard.id,
        // ALLOC: as above.
        id: ask.id.to_owned(),
        realtime: ask.realtime,
    })?;
    // As the engine's get: a version is compared only with a document that
    // exists; a missing one is not found whatever version was asked.
    if doc.found && ask.version != MATCH_ANY && doc.version != ask.version {
        return Err(refuse::on(
            refuse::conflict(format!(
                "[{}]: version conflict, current version [{}] is different than the one provided [{}]",
                ask.id, doc.version, ask.version
            )),
            shard,
        ));
    }
    if !doc.found {
        return Ok(GetResult {
            // ALLOC: as above.
            index: shard.index.name.clone(),
            id: doc.id,
            seq_no: UNASSIGNED_SEQ_NO,
            primary_term: 0,
            version: NOT_FOUND,
            found: None,
        });
    }
    let source = if fetch_whole {
        source(ask, doc.source.as_deref().unwrap_or_default())?
    } else {
        Vec::new()
    };
    let meta_fields = match doc.routing {
        None => Vec::new(),
        Some(routing) => vec![DocumentField {
            // ALLOC: one field a routed document.
            name: "_routing".to_owned(),
            values: vec![GenericValue::String(routing)],
        }],
    };
    Ok(GetResult {
        // ALLOC: as above.
        index: shard.index.name.clone(),
        id: doc.id,
        seq_no: doc.seq_no,
        primary_term: doc.primary_term,
        version: doc.version,
        found: Some(Found {
            source,
            fields: Vec::new(),
            meta_fields,
        }),
    })
}

/// Whether the source is fetched when no fetch context says, as
/// `ShardGetService.normalizeFetchSourceContent` decides: stored fields
/// absent or naming `_source` fetch it, any other list does not. A stored
/// field other than `_source` is refused: the engines keep none.
///
/// # Errors
///
/// A stored field other than `_source`, named.
fn stored_fields_fetch_source(ask: &Ask<'_>) -> Result<bool, RemoteException> {
    let Some(fields) = ask.stored_fields else {
        return Ok(true);
    };
    if let Some(other) = fields.iter().find(|f| f.as_str() != "_source") {
        return Err(refuse::unsupported(format!(
            "[{}]: stored_fields [{other}] are not served on a hybrid or ebs shard",
            ask.id
        )));
    }
    Ok(ask.fetch_source.is_some() || !fields.is_empty())
}

/// The source as the request's fetch context filters it: whole, none, or
/// its included and not excluded fields.
fn source(ask: &Ask<'_>, whole: &str) -> Result<Vec<u8>, RemoteException> {
    let Some(fetch) = ask.fetch_source else {
        // ALLOC: one document's source, bounded by what the engine read.
        return Ok(whole.as_bytes().to_vec());
    };
    if !fetch.fetch {
        return Ok(Vec::new());
    }
    // Stock's patterns are an automaton where `*` crosses dots; the filter
    // here matches a segment at a time, so only plain paths mean the same.
    if let Some(pattern) = fetch
        .includes
        .iter()
        .chain(&fetch.excludes)
        .find(|p| p.contains('*'))
    {
        return Err(refuse::unsupported(format!(
            "[{}]: _source pattern [{pattern}] with a wildcard is not served on a hybrid or ebs shard",
            ask.id
        )));
    }
    // ALLOC: one reference a pattern.
    let includes: Vec<&str> = fetch.includes.iter().map(String::as_str).collect();
    // ALLOC: as above.
    let excludes: Vec<&str> = fetch.excludes.iter().map(String::as_str).collect();
    let filter = Filter::new(&includes, &excludes)
        .map_err(|e| refuse::unsupported(format!("[{}]: _source filter: {e:?}", ask.id)))?;
    match filter {
        // ALLOC: as above.
        None => Ok(whole.as_bytes().to_vec()),
        Some(filter) => {
            // ALLOC: at most the whole source.
            let mut out = Vec::with_capacity(whole.len());
            filter
                .apply(whole.as_bytes(), &mut out)
                .map_err(|e| refuse::illegal_state(format!("[{}]: _source filter: {e}", ask.id)))?;
            Ok(out)
        }
    }
}

/// The shard a single-shard request names, and the copy held of it.
fn held(shards: &dyn Shards, shard: Option<&ShardId>) -> Result<ShardId, RemoteException> {
    let Some(shard) = shard else {
        return Err(refuse::unsupported(
            "a shard read with no resolved shard".to_owned(),
        ));
    };
    if shards.copy(shard).is_none() {
        return Err(refuse::not_held(shard));
    }
    Ok(shard.clone())
}

/// The `get[s]` handler.
pub(super) struct Get {
    shards: Arc<dyn Shards>,
}

impl Get {
    pub(super) fn new(shards: Arc<dyn Shards>) -> Self {
        Self { shards }
    }
}

impl Handler for Get {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let asked = GetRequest::read(&mut Input::new(request.message))
            .map_err(|e| refuse::malformed(&e))?;
        let shard = held(self.shards.as_ref(), asked.header.shard.as_ref())?;
        let result = read_one(
            self.shards.as_ref(),
            &shard,
            &Ask {
                id: &asked.id,
                stored_fields: asked.stored_fields.as_deref(),
                version: asked.version,
                version_type: asked.version_type,
                fetch_source: asked.fetch_source.as_ref(),
                realtime: asked.realtime || asked.refresh,
            },
        )?;
        result.write(out).map_err(|e| refuse::malformed(&e))
    }
}

/// The `mget[shard][s]` handler: each item read on its own, a failed one
/// answered as that item's failure, as `TransportShardMultiGetAction` does.
pub(super) struct MultiGet {
    shards: Arc<dyn Shards>,
}

impl MultiGet {
    pub(super) fn new(shards: Arc<dyn Shards>) -> Self {
        Self { shards }
    }
}

impl Handler for MultiGet {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let asked = MultiGetShardRequest::read(&mut Input::new(request.message))
            .map_err(|e| refuse::malformed(&e))?;
        let shard = held(self.shards.as_ref(), asked.header.shard.as_ref())?;
        // ALLOC: one answer per item of a request the transport bounded.
        let mut items = Vec::with_capacity(asked.items.len());
        for (location, item) in &asked.items {
            let ask = Ask {
                id: &item.id,
                stored_fields: item.stored_fields.as_deref(),
                version: item.version,
                version_type: item.version_type,
                fetch_source: item.fetch_source.as_ref(),
                realtime: asked.realtime || asked.refresh,
            };
            items.push(match read_one(self.shards.as_ref(), &shard, &ask) {
                // The copy gone: the whole request fails so the coordinator
                // tries another, as `TransportShardMultiGetAction` rethrows.
                Err(cause) if refuse::shard_not_available(&cause) => return Err(cause),
                Ok(result) => MultiGetShardItem {
                    location: *location,
                    response: Some(result),
                    failure: None,
                },
                Err(cause) => MultiGetShardItem {
                    location: *location,
                    response: None,
                    failure: Some(MultiGetFailure {
                        // ALLOC: one index name and id per failed item.
                        index: item.index.clone(),
                        id: item.id.clone(),
                        cause: WireException::new(cause),
                    }),
                },
            });
        }
        MultiGetShardResponse { items }
            .write(out)
            .map_err(|e| refuse::malformed(&e))
    }
}
