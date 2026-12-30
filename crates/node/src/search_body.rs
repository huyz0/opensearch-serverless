//! The body of a search request, streamed through the recorder with its
//! growth reserved first, and the URL parameters that adjust it; the
//! documents its `terms` lookups read.

use std::cell::RefCell;
use std::sync::Arc;

use oss_blob::BlobStore;
use oss_reader::dsl::{DslError, MAX_RECORDED_BYTES, ParseHost, Recorder, SearchSource, source};
use oss_reader::failure::Failure;
use oss_rest::{Body, Request, RestError};

use super::scope::ReadView;
use super::{Answer, bad_request};

/// The longest body kept to send on to another serverless cluster: the
/// recording's own bound.
const MAX_KEPT_BYTES: usize = MAX_RECORDED_BYTES;

/// The body streamed through the recorder, its growth reserved first.
pub(super) fn record_body(req: &mut Request<'_>) -> Result<Recorder, Answer> {
    record_body_kept(req, None).map(|(rec, _)| rec)
}

/// [`record_body`], the raw bytes also copied to `kept` when there is one,
/// each chunk's copy reserved first: a search of a point in time another
/// serverless cluster holds is sent there as it came. A body longer than
/// [`MAX_KEPT_BYTES`] is not kept: the copy is dropped and its reservation
/// given back, and `true` says so.
pub(super) fn record_body_kept(
    req: &mut Request<'_>,
    mut kept: Option<&mut Vec<u8>>,
) -> Result<(Recorder, bool), Answer> {
    let mut rec = Recorder::new(MAX_RECORDED_BYTES);
    let mut tokenizer = source::tokenizer();
    let body = req.body();
    // What the copy holds reserved, apart from the recording's share.
    let mut copied: usize = 0;
    let mut over = false;
    loop {
        // What the recording may grow to is reserved before it grows.
        let left = body
            .declared_length()
            .map(|n| n.saturating_sub(body.bytes_read()));
        let chunk = left.map_or(body.max_chunk(), |n| {
            usize::try_from(n).map_or(body.max_chunk(), |n| n.min(body.max_chunk()))
        });
        let held = body.reserved().saturating_sub(copied);
        let more = rec.bytes_after(chunk).saturating_sub(held);
        if more > 0 {
            body.reserve(more).map_err(Answer::Rest)?;
        }
        let copying = kept.is_some() && !over;
        if copying {
            // The copy's growth: at most one chunk, the rest given back.
            body.reserve(chunk).map_err(Answer::Rest)?;
        }
        let Some(read) = body.next_chunk().map_err(Answer::Rest)? else {
            if copying {
                body.release(chunk);
            }
            break;
        };
        super::insights::note_body(read);
        tokenizer.feed(read, &mut rec).map_err(bad_request)?;
        let n = read.len();
        if let Some(kept) = kept.as_deref_mut().filter(|_| copying) {
            if copied.saturating_add(n) > MAX_KEPT_BYTES {
                *kept = Vec::new();
                body.release(copied.saturating_add(chunk));
                copied = 0;
                over = true;
                continue;
            }
            // ALLOC: a copy of the body, at most MAX_KEPT_BYTES, its exact
            // growth reserved above.
            kept.try_reserve_exact(n)
                .map_err(|_| Answer::Rest(RestError::too_large()))?;
            kept.extend_from_slice(read);
            body.release(chunk.saturating_sub(n));
            copied = copied.saturating_add(n);
        }
    }
    tokenizer.finish(&mut rec).map_err(bad_request)?;
    Ok((rec, over))
}

/// The body, streamed through the recorder, and the URL parameters; its
/// `terms` lookups read from `docs`.
pub(super) fn read_source(
    req: &mut Request<'_>,
    view: Option<&ReadView>,
    docs: Docs<'_>,
) -> Result<SearchSource, Answer> {
    let rec = record_body(req)?;
    parse_recorded_source(req, &rec, view, docs)
}

/// Parses a recorded body, reading any documents its query needs.
pub(super) fn parse_recorded_source(
    req: &mut Request<'_>,
    rec: &Recorder,
    view: Option<&ReadView>,
    docs: Docs<'_>,
) -> Result<SearchSource, Answer> {
    let mut source = parse_recorded(req, rec, view, docs, SearchSource::parse_hosted)?;
    let from = req.param("from");
    let size = req.param("size");
    source
        .apply_params(from.as_deref(), size.as_deref())
        .map_err(bad_request)?;
    Ok(source)
}

/// Parses a Count request body before applying URL options.
pub(super) fn parse_recorded_count_source(
    req: &mut Request<'_>,
    rec: &Recorder,
    view: Option<&ReadView>,
    docs: Docs<'_>,
) -> Result<SearchSource, Answer> {
    parse_recorded(req, rec, view, docs, SearchSource::parse_count_hosted)
}

type BodyParser =
    for<'r> fn(&'r Recorder, &'r RefCell<dyn ParseHost + 'r>) -> Result<SearchSource, DslError>;

fn parse_recorded(
    req: &mut Request<'_>,
    rec: &Recorder,
    view: Option<&ReadView>,
    docs: Docs<'_>,
    parse: BodyParser,
) -> Result<SearchSource, Answer> {
    let guard = match view {
        Some(view) => view.check(rec, req)?,
        None => None,
    };
    let place = req.item_place();
    let host = RefCell::new(SearchHost {
        place,
        body: req.body(),
        docs,
        refused: None,
        status: None,
    });
    let parsed = parse(rec, &host);
    let host = host.into_inner();
    if let Some(refused) = host.refused {
        return Err(Answer::Rest(refused));
    }
    let mut source = parsed.map_err(|e| match host.status {
        // ALLOC: error path; one box.
        Some(status) => Answer::Search(Box::new(oss_reader::failure::SearchError::request(
            status,
            e.into_failure(),
        ))),
        None => bad_request(e),
    })?;
    source.source.guard = guard;
    Ok(source)
}

/// Where a search's `terms` lookups read their documents.
pub trait DocSource: Send + Sync {
    /// The `_source` of document `id` of `index`, as a realtime get with
    /// `routing` reads it; `None` when there is no such document.
    ///
    /// # Errors
    ///
    /// The get's failure, answered as the get answers it.
    fn source(
        &self,
        index: &str,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<Vec<u8>>, RestError>;

    /// [`DocSource::source`] with the document's version, for an indexed
    /// `percolate` document. A source that has no versions refuses.
    ///
    /// # Errors
    ///
    /// As [`DocSource::source`].
    fn document(
        &self,
        index: &str,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<(Vec<u8>, i64)>, RestError> {
        let _ = (index, id, routing);
        Err(RestError::illegal_argument(
            "percolating an indexed document is not supported here",
        ))
    }
}

/// What a request's `terms` lookups read from.
#[derive(Clone, Copy)]
pub(super) enum Docs<'a> {
    /// The node's document gets.
    Read(&'a dyn DocSource),
    /// None: a lookup is refused, as this names it.
    Refused(&'static str),
    /// Parse a request that will be rejected without reading any documents.
    SyntaxOnly,
    /// Parse a request only to place it: no document is read, and an indexed
    /// document a query percolates reads as an empty one.
    Placing,
}

impl<S: BlobStore + 'static> super::SearchService<S> {
    /// Installs where `terms` lookups read their documents. False when one
    /// is installed already.
    pub fn set_doc_source(&self, docs: Arc<dyn DocSource>) -> bool {
        self.docs.set(docs).is_ok()
    }

    /// What this node's `terms` lookups read from. Refused under the
    /// security plugin, which would have to authorise and narrow each
    /// document read.
    pub(super) fn lookup_docs(&self) -> Docs<'_> {
        if self.scope.get().is_some() {
            return Docs::Refused("the [terms] lookup with the security plugin on");
        }
        match self.docs.get() {
            Some(docs) => Docs::Read(docs.as_ref()),
            None => Docs::Refused("the [terms] lookup here"),
        }
    }
}

/// What the request lends its body's parse: the body's reservation,
/// charged for what a `wrapper` query's held source and a `terms` lookup's
/// document take, and the document reads of its lookups. A refusal is kept
/// to answer as the reservation or the get words it.
struct SearchHost<'a, 'b> {
    /// Where an index a lookup reads is served: another serverless
    /// cluster's is refused, never read here.
    place: Option<oss_rest::SharedItemPlace>,
    body: &'a mut Body<'b>,
    docs: Docs<'a>,
    refused: Option<RestError>,
    /// The status a refusal the parse words is answered with.
    status: Option<u16>,
}

impl SearchHost<'_, '_> {
    /// Refuses a read of an index another serverless cluster holds: the
    /// read would find nothing here, or a stale copy. A name that is no one
    /// index (a pattern, date math) is not placed, as in a path, and fails
    /// as the read fails.
    fn placed_here(&mut self, index: &str) -> Result<(), DslError> {
        let concrete = !index.is_empty()
            && index != "_all"
            && !index.starts_with(['-', '_', '<'])
            && !index.contains(['*', '?', ':']);
        let Some(place) = self.place.as_ref().filter(|_| concrete) else {
            return Ok(());
        };
        place.place(index).map_err(|(status, exception)| {
            // What the client is answered: `refused` wins over the parse's
            // own failure below.
            self.refused = Some(RestError::exception(status, exception));
            DslError::Failure(Failure::plain(
                "illegal_argument_exception",
                "the lookup names an index another serverless cluster holds",
            ))
        })
    }
}

impl ParseHost for SearchHost<'_, '_> {
    fn reserve(&mut self, bytes: usize) -> Result<(), DslError> {
        self.body.reserve(bytes).map_err(|e| {
            self.refused = Some(e);
            DslError::Failure(Failure::plain(
                "circuit_breaking_exception",
                "the request body pool cannot hold what the query reads",
            ))
        })
    }

    fn release(&mut self, bytes: usize) {
        self.body.release(bytes);
    }

    fn fetch_source(
        &mut self,
        index: &str,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<Vec<u8>>, DslError> {
        let docs = match self.docs {
            Docs::Read(docs) => docs,
            Docs::SyntaxOnly | Docs::Placing => return Ok(None),
            Docs::Refused(what) => return Err(DslError::unsupported(what)),
        };
        self.placed_here(index)?;
        docs.source(index, id, routing).map_err(|e| {
            self.refused = Some(e);
            DslError::Failure(Failure::plain(
                "illegal_state_exception",
                "the [terms] lookup's get failed",
            ))
        })
    }

    fn fetch_document(
        &mut self,
        index: &str,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<(Vec<u8>, i64)>, DslError> {
        let docs = match self.docs {
            Docs::Read(docs) => docs,
            Docs::SyntaxOnly => return Ok(None),
            // ALLOC: two bytes, only while a search is placed.
            Docs::Placing => return Ok(Some((b"{}".to_vec(), 1))),
            Docs::Refused(_) => {
                return Err(DslError::unsupported(
                    "percolating an indexed document here",
                ));
            }
        };
        self.placed_here(index)?;
        docs.document(index, id, routing).map_err(|e| {
            self.refused = Some(e);
            DslError::Failure(Failure::plain(
                "illegal_state_exception",
                "the indexed [percolate] document's get failed",
            ))
        })
    }

    fn refuse(&mut self, status: u16, failure: Failure) -> DslError {
        self.status = Some(status);
        DslError::Failure(failure)
    }
}

impl<S: BlobStore + 'static> super::SearchService<S> {
    /// Places a search that names no index by the view its body names,
    /// before any document or view is read: the body is recorded with a copy
    /// and parsed for its syntax alone. A view another serverless cluster
    /// holds is searched there, the body sent as it came, and `None` is
    /// returned; one served here gives back the recording.
    pub(super) fn place_view_search(
        &self,
        req: &mut Request<'_>,
        resp: &mut oss_rest::Response<'_>,
    ) -> Result<Option<Recorder>, Answer> {
        use crate::route_util::continuation::{Placed, place_or_send};
        // ALLOC: the body's copy, grown and reserved as it is read.
        let mut raw = Vec::new();
        let (rec, over) = record_body_kept(req, Some(&mut raw))?;
        let copied = raw.len();
        // A body that does not parse to place it (a lookup's version asked
        // of the empty stand-in, say) is served here, where its parse
        // answers for it.
        let id = parse_recorded_source(req, &rec, None, Docs::Placing)
            .ok()
            .and_then(|probe| probe.pit)
            .map(|pit| pit.id);
        let Some(id) = id else {
            req.body().release(copied);
            return Ok(Some(rec));
        };
        let (_, tag) = oss_format::split_view_tag(&id);
        let placed = if over {
            // Too long to have been kept: placed by one answer, and never
            // sent on with the copy it does not have.
            match req.continued(tag).map_err(Answer::Rest)? {
                oss_rest::Continued::Here => Placed::Here(""),
                oss_rest::Continued::Gone => Placed::Missing,
                oss_rest::Continued::Elsewhere => {
                    return Err(Answer::Rest(RestError::too_large()));
                }
            }
        } else {
            place_or_send(req, resp, &id, raw).map_err(Answer::Rest)?
        };
        req.body().release(copied);
        match placed {
            Placed::Here(_) => Ok(Some(rec)),
            Placed::Sent => Ok(None),
            Placed::Missing => Err(super::frozen::missing(&id)),
        }
    }
}
