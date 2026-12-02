//! The body of a search request, streamed through the recorder with its
//! growth reserved first, and the URL parameters that adjust it.

use std::cell::RefCell;

use oss_reader::dsl::{DslError, MAX_RECORDED_BYTES, Recorder, Reserve, SearchSource, source};
use oss_reader::failure::Failure;
use oss_rest::{Body, Request, RestError};

use super::scope::ReadView;
use super::{Answer, bad_request};

/// The body streamed through the recorder, its growth reserved first.
pub(super) fn record_body(req: &mut Request<'_>) -> Result<Recorder, Answer> {
    let mut rec = Recorder::new(MAX_RECORDED_BYTES);
    let mut tokenizer = source::tokenizer();
    let body = req.body();
    loop {
        // What the recording may grow to is reserved before it grows.
        let left = body
            .declared_length()
            .map(|n| n.saturating_sub(body.bytes_read()));
        let chunk = left.map_or(body.max_chunk(), |n| {
            usize::try_from(n).map_or(body.max_chunk(), |n| n.min(body.max_chunk()))
        });
        let more = rec.bytes_after(chunk).saturating_sub(body.reserved());
        if more > 0 {
            body.reserve(more).map_err(Answer::Rest)?;
        }
        let Some(chunk) = body.next_chunk().map_err(Answer::Rest)? else {
            break;
        };
        tokenizer.feed(chunk, &mut rec).map_err(bad_request)?;
    }
    tokenizer.finish(&mut rec).map_err(bad_request)?;
    Ok(rec)
}

/// The body, streamed through the recorder, and the URL parameters.
pub(super) fn read_source(
    req: &mut Request<'_>,
    view: Option<&ReadView>,
) -> Result<SearchSource, Answer> {
    let rec = record_body(req)?;
    if let Some(view) = view {
        view.check(&rec, req)?;
    }
    let charge = RefCell::new(BodyCharge {
        body: req.body(),
        refused: None,
    });
    let parsed = SearchSource::parse_reserving(&rec, &charge);
    if let Some(refused) = charge.into_inner().refused {
        return Err(Answer::Rest(refused));
    }
    let mut source = parsed.map_err(bad_request)?;
    let from = req.param("from");
    let size = req.param("size");
    source
        .apply_params(from.as_deref(), size.as_deref())
        .map_err(bad_request)?;
    Ok(source)
}

/// The request body's reservation, charged for what a `wrapper` query's
/// held source takes while the body is parsed; a refusal is kept to answer
/// as the reservation words it.
struct BodyCharge<'a, 'b> {
    body: &'a mut Body<'b>,
    refused: Option<RestError>,
}

impl Reserve for BodyCharge<'_, '_> {
    fn reserve(&mut self, bytes: usize) -> Result<(), DslError> {
        self.body.reserve(bytes).map_err(|e| {
            self.refused = Some(e);
            DslError::Failure(Failure::plain(
                "circuit_breaking_exception",
                "the request body pool cannot hold the wrapper query's source",
            ))
        })
    }

    fn release(&mut self, bytes: usize) {
        self.body.release(bytes);
    }
}
