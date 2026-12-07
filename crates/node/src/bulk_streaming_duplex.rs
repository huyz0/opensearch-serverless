//! Apply complete batches and send each result while the upload remains open.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use oss_mem::{Pool, Reservation};
use oss_rest::{Body, Length, Request, Response, RestError, TransportPiece};
use oss_writer::bulk::{BodyReader, Bulk, Defaults, Op, write_open};

use super::super::{BulkService, RoleTarget, RoleUpdates, now_millis};
use crate::route_util::refuse;

const RESPONSE_BYTES: usize = 4 << 20;

pub(super) struct Batching {
    pub(super) pieces: Option<usize>,
    pub(super) interval: Option<Duration>,
}

pub(super) fn stream(
    service: &BulkService,
    req: &mut Request<'_>,
    resp: &mut Response<'_>,
    batching: Batching,
) -> Result<(), RestError> {
    let media_type = req
        .header("content-type")
        .and_then(|raw| raw.split(';').next())
        .map(str::trim)
        .filter(|value| matches!(*value, "application/json" | "application/x-ndjson"))
        .ok_or_else(|| RestError::illegal_argument("streaming bulk requires JSON or NDJSON"))?;
    if req.param("filter_path").is_some() {
        return Err(RestError::illegal_argument(
            "filter_path is not supported for streaming bulk",
        ));
    }
    let defaults = Defaults {
        index: req
            .path_param("index")
            .or_else(|| req.param("index"))
            .map(|value| value.into_owned()),
        routing: req.param("routing").map(|value| value.into_owned()),
        pipeline: req.param("pipeline").map(|value| value.into_owned()),
        require_alias: req
            .param("require_alias")
            .is_some_and(|value| value == "true"),
    };
    if let Some(value) = req.param("wait_for_active_shards") {
        crate::doc_route::write_params::active_shards(&value)?;
    }
    let refresh = super::super::refresh(req.param("refresh").as_deref())?;
    let grant = service
        .budget
        .acquire(service.config.slice_bytes, service.config.max_wait)?;
    req.body().reserve(grant.bytes())?;
    let mut input = BatchReader {
        defaults: &defaults,
        piece: BodyReader::new(&defaults),
        piece_cost: 0,
        limit: grant.bytes(),
        batching,
    };
    let first = input
        .next(req.body())?
        .map(|batch| apply(service, req, batch, refresh))
        .transpose()?;
    let mut out = resp.start(200, Some(media_type), Length::Chunked, &[])?;
    if let Some(first) = first {
        out.write_transport_chunk(&first.bytes)?;
        drop(first);
        while let Some(batch) = input.next(req.body())? {
            let frame = apply(service, req, batch, refresh)?;
            out.write_transport_chunk(&frame.bytes)?;
        }
    }
    out.finish()
}

struct Batch {
    ops: Vec<Op>,
    cost: usize,
}

struct BatchReader<'a> {
    defaults: &'a Defaults,
    piece: BodyReader<'a>,
    piece_cost: usize,
    limit: usize,
    batching: Batching,
}

impl BatchReader<'_> {
    fn next(&mut self, body: &mut Body<'_>) -> Result<Option<Batch>, RestError> {
        // ALLOC: complete operations of one admitted batch, bounded by the grant.
        let mut ops = Vec::new();
        let mut pieces = 0usize;
        let mut batch_cost = 0usize;
        let mut deadline = None;
        loop {
            match body.next_transport_piece(deadline)? {
                TransportPiece::Data(bytes, complete) => {
                    self.piece_cost = self.piece_cost.saturating_add(parse_bound(bytes));
                    if batch_cost.saturating_add(self.piece_cost) > self.limit {
                        return Err(batch_too_large());
                    }
                    self.piece.feed(bytes)?;
                    if !complete {
                        continue;
                    }
                    self.piece.finish()?;
                    // ALLOC: moves the individual piece's operations into the admitted batch.
                    ops.append(&mut self.piece.take());
                    self.piece = BodyReader::new(self.defaults);
                    batch_cost = batch_cost.saturating_add(std::mem::take(&mut self.piece_cost));
                    pieces = pieces.saturating_add(1);
                    if pieces == 1 {
                        deadline = self
                            .batching
                            .interval
                            .and_then(|interval| Instant::now().checked_add(interval));
                    }
                    if self.batching.pieces.is_none_or(|limit| pieces < limit) {
                        continue;
                    }
                }
                TransportPiece::BatchElapsed => {}
                TransportPiece::End => {
                    return Ok((!ops.is_empty()).then_some(Batch {
                        ops,
                        cost: batch_cost,
                    }));
                }
            }
            if !ops.is_empty() {
                return Ok(Some(Batch {
                    ops,
                    cost: batch_cost,
                }));
            }
            pieces = 0;
            batch_cost = 0;
            deadline = None;
        }
    }
}

fn parse_bound(bytes: &[u8]) -> usize {
    // JSON and source scratch, the allocation growth of the operation lists,
    // and at most one operation per NDJSON line.
    let lines = bytes.iter().filter(|&&byte| byte == b'\n').count();
    bytes
        .len()
        .saturating_mul(4)
        .saturating_add(lines.saturating_mul(size_of::<Op>().saturating_mul(8)))
}

fn batch_too_large() -> RestError {
    refuse(
        429,
        "circuit_breaking_exception",
        "streaming bulk batch exceeds its memory grant",
    )
}

fn apply(
    service: &BulkService,
    req: &mut Request<'_>,
    batch: Batch,
    refresh: bool,
) -> Result<Frame, RestError> {
    let started = Instant::now();
    let mut target = RoleTarget::new(&service.role);
    let mut ids = service.ids.generator();
    let mut updates = RoleUpdates::new(&service.role, service.scripts.as_deref());
    let budget = req.body().budget();
    let mut pipelines = service
        .ingest
        .as_ref()
        .map(|set| set.run_in(budget.clone()));
    let mut bulk =
        Bulk::new(&mut target, &mut ids, now_millis(), refresh).with_updates(&mut updates);
    if let Some(pipelines) = pipelines.as_mut() {
        bulk = bulk.with_ingest(pipelines);
    }
    let item_budget = bulk
        .items_bytes_with(batch.ops.len())
        .saturating_add(batch.cost);
    let _items = budget
        .try_reserve(Pool::RequestBodies, item_budget)
        .map_err(|error| RestError::circuit_breaking(&error, "<http_request>"))?;
    bulk.slice(&batch.ops)?;
    let items = bulk.finish()?;
    let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let encode = |writer: &mut dyn Write| -> io::Result<()> {
        write_open(writer, took, &items, false)?;
        writer.write_all(b"]}")
    };
    let mut size = FrameSize(0);
    encode(&mut size).map_err(|_| batch_too_large())?;
    let held = budget
        .try_reserve(Pool::RequestBodies, size.0)
        .map_err(|error| RestError::circuit_breaking(&error, "<http_request>"))?;
    // ALLOC: one bounded response frame, its measured length reserved above.
    let mut bytes = Vec::with_capacity(size.0);
    encode(&mut bytes)?;
    Ok(Frame { bytes, _held: held })
}

struct Frame {
    bytes: Vec<u8>,
    _held: Reservation,
}

struct FrameSize(usize);

impl Write for FrameSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        if self.0 > RESPONSE_BYTES {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
