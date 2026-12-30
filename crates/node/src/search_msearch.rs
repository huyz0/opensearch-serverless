//! `GET|POST [/{index}]/_msearch`: several searches in one request.
//!
//! Ported from `RestMultiSearchAction` and `MultiSearchResponse`
//! (server/src/main/java/org/opensearch/rest/action/search/RestMultiSearchAction.java,
//! server/src/main/java/org/opensearch/action/search/MultiSearchResponse.java)
//! at OpenSearch 3.10.0 for the `index` header key. The body streams a line
//! at a time; each search runs as its body line ends and its item is written
//! at once, so only one search's buffers are held at a time.

use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use oss_blob::BlobStore;
use oss_reader::dsl::source::tokenizer;
use oss_reader::dsl::{DslError, MAX_RECORDED_BYTES, Recorder, SearchSource};
use oss_rest::json::Tokenizer;
use oss_rest::ndjson::{LineSink, Splitter};
use oss_rest::{
    BodyWriter, JSON, Length, Method, Request, Response, RestError, RouteError, Router,
};

use oss_reader::dsl::url_params::UrlParams;

use super::multi::{NO_HITS, parse_flag};
use super::scope::{ItemScope, ItemView, ReadView};
use super::uri_query::route::Route;
use super::{Answer, SearchService, bad_request};

#[path = "search_msearch_header.rs"]
mod header;

use header::{Header, check_search_type, header_index};

/// The most bytes a header line may record.
const MAX_HEADER_BYTES: usize = 64 << 10;

#[path = "search_msearch_options.rs"]
mod options;
use options::{MSEARCH_PARAMS, check_hints};

/// The routes of `_msearch` and `_msearch/template`, with and without an
/// index, by GET and POST.
pub(super) fn routes<S: BlobStore + 'static>(
    router: Router,
    service: Arc<SearchService<S>>,
) -> Result<Router, RouteError> {
    let mut router = router;
    for method in [Method::Get, Method::Post] {
        for (path, template) in [
            ("/_msearch", false),
            ("/{index}/_msearch", false),
            ("/_msearch/template", true),
            ("/{index}/_msearch/template", true),
        ] {
            let service = Arc::clone(&service);
            router = router.route(
                method,
                path,
                MSEARCH_PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                    service.msearch(req, resp, template)
                },
            )?;
        }
    }
    Ok(router)
}

fn not_supported(what: &str) -> Vec<u8> {
    // ALLOC: error path; one item body.
    rest_item(&RestError::illegal_argument(format!(
        "{what} is not supported by this node yet"
    )))
}

/// An item that failed: the error body, carrying its status.
fn rest_item(e: &RestError) -> Vec<u8> {
    // ALLOC: error path; one item body.
    let mut out = Vec::new();
    // Writing to a Vec cannot fail.
    let _ = e.write_body(&mut out);
    out
}

pub(super) fn answer_item(answer: Answer) -> Vec<u8> {
    match answer {
        Answer::Rest(e) => rest_item(&e),
        Answer::Search(e) => e.to_body(),
    }
}

/// Reads lines and runs each search as its body line ends.
struct Items<'s, 'r, 'a, S: BlobStore + 'static> {
    service: &'s SearchService<S>,
    default: Option<String>,
    /// Reads the index a header names, in a namespace.
    map: Option<oss_rest::SharedIndexMap>,
    /// Each body line is a template request, not a search body.
    template: bool,
    /// `rest_total_hits_as_int` on the URL: every item writes its total as a number.
    total_as_int: bool,
    /// `typed_keys` on the URL: every item writes its aggregations' keys typed.
    typed_keys: bool,
    resp: Option<&'r mut Response<'a>>,
    out: Option<BodyWriter<'r, 'a>>,
    items: usize,
    in_body: bool,
    parts: bool,
    header: Recorder,
    header_tokens: Tokenizer,
    header_fail: Option<DslError>,
    body: Recorder,
    body_tokens: Tokenizer,
    body_fail: Option<DslError>,
    /// The index to search, or the item that stands for the refusal.
    target: Result<Header, Vec<u8>>,
    /// What each item may read; none when no security scope is installed.
    scope: Option<Box<dyn ItemScope>>,
    /// Where each item's names are served; none when the router places none.
    place: Option<oss_rest::SharedItemPlace>,
}

impl<'s, 'r, 'a, S: BlobStore + 'static> Items<'s, 'r, 'a, S> {
    fn new(
        service: &'s SearchService<S>,
        default: Option<String>,
        map: Option<oss_rest::SharedIndexMap>,
        template: bool,
        total_as_int: bool,
        typed_keys: bool,
        resp: &'r mut Response<'a>,
    ) -> Self {
        Self {
            service,
            default,
            map,
            template,
            total_as_int,
            typed_keys,
            resp: Some(resp),
            out: None,
            items: 0,
            in_body: false,
            parts: false,
            header: Recorder::new(MAX_HEADER_BYTES),
            header_tokens: tokenizer(),
            header_fail: None,
            body: Recorder::new(MAX_RECORDED_BYTES),
            body_tokens: tokenizer(),
            body_fail: None,
            target: Err(Vec::new()),
            scope: None,
            place: None,
        }
    }

    /// The bytes the recorders may grow to when `chunk` more is fed.
    fn bytes_after(&self, chunk: usize) -> usize {
        if self.in_body {
            self.body.bytes_after(chunk)
        } else {
            self.header.bytes_after(chunk)
        }
    }

    /// Writes one item, opening the response with the first.
    fn emit(&mut self, item: &[u8]) -> Result<(), RestError> {
        if self.out.is_none() {
            let Some(resp) = self.resp.take() else {
                return Ok(());
            };
            // The head goes out before the later sub-searches run: a cost
            // header would be partial.
            resp.without_cost_header();
            let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
            out.write_all(b"{\"responses\":[")?;
            self.out = Some(out);
        }
        if let Some(out) = self.out.as_mut() {
            if self.items > 0 {
                out.write_all(b",")?;
            }
            out.write_all(item)?;
        }
        self.items = self.items.saturating_add(1);
        Ok(())
    }

    /// Ends the response with its `took`; `Err` when nothing was answered.
    fn finish(mut self, started: Instant) -> Result<(), RestError> {
        let Some(mut out) = self.out.take() else {
            return Err(RestError::exception(
                400,
                oss_rest::Exception::new(
                    "action_request_validation_exception",
                    "Validation Failed: 1: no requests added;",
                ),
            ));
        };
        let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        write!(out, "],\"took\":{took}}}")?;
        out.flush()?;
        out.finish()
    }

    /// The search the body line is: parsed, or rendered from its template.
    /// The indexes an item's header names, without the unavailable ones when it says so.
    fn item_targets(&self, header: &Header) -> Result<Vec<String>, RestError> {
        let targets = self.service.expand_names(header.index.split(','))?;
        if header.ignore_unavailable {
            self.service.skip_unavailable(targets)
        } else {
            Ok(targets)
        }
    }

    /// One item with a header and a parsed body: refused by name before
    /// anything is resolved, so a refusal tells nothing of what exists, then
    /// run under its own view.
    fn item(&self, header: &Header) -> Vec<u8> {
        if let Some(place) = &self.place
            && let Some(Err((status, e))) = header
                .index
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(|name| place.place(name))
                .find(Result::is_err)
        {
            return rest_item(&RestError::exception(status, e));
        }
        let item = match &self.scope {
            Some(scope) => {
                let names: Vec<&str> = std::iter::once(header.index.as_str()).collect();
                match scope.scope(&names) {
                    Ok(item) => item,
                    Err(e) => return rest_item(&e),
                }
            }
            None => ItemView::default(),
        };
        let view = item.view;
        let guard = match &view {
            Some(view) => match view.check_body(&self.body) {
                Ok(guard) => guard,
                Err(answer) => return answer_item(answer),
            },
            None => None,
        };
        // A list the configuration lets drop its forbidden names reads the rest.
        let narrowed;
        let header = match &item.only {
            Some(only) if only.is_empty() => return Self::answered(Ok(NO_HITS.to_vec())),
            Some(only) => {
                narrowed = header.with_index(only.clone());
                &narrowed
            }
            None => header,
        };
        match self.item_targets(header) {
            Err(e) => rest_item(&e),
            Ok(targets) if targets.is_empty() => Self::answered(Ok(NO_HITS.to_vec())),
            Ok(targets) => match self.item_source() {
                Ok(mut source) => {
                    source.source.guard = guard;
                    self.run(&targets, header.route(), &mut source, view.as_ref())
                }
                Err(answer) => answer_item(answer),
            },
        }
    }

    fn item_source(&self) -> Result<SearchSource, Answer> {
        let mut source = if self.template {
            self.service.template_item(&self.body)?
        } else {
            SearchSource::parse(&self.body).map_err(bad_request)?
        };
        if self.total_as_int || self.typed_keys {
            let on = |flag: bool| flag.then_some("true");
            let params = UrlParams {
                rest_total_hits_as_int: on(self.total_as_int),
                typed_keys: on(self.typed_keys),
                ..UrlParams::default()
            };
            source.apply_url(&params).map_err(bad_request)?;
        }
        super::uri_query::stamp(&mut source);
        Ok(source)
    }

    fn run(
        &self,
        targets: &[String],
        route: Route<'_>,
        source: &mut SearchSource,
        view: Option<&ReadView>,
    ) -> Vec<u8> {
        let [index] = targets else {
            // No index's default pipeline runs over several indexes.
            if let Err(answer) = super::scope::narrow(source, view) {
                return answer_item(answer);
            }
            return Self::answered(self.service.search_bytes_many(targets, source, route, None));
        };
        // Held until the item is answered.
        let _pipeline = match self.service.run_item_pipeline(index, source) {
            Ok(held) => held,
            Err(answer) => return answer_item(answer),
        };
        // After the pipeline, so nothing a processor does can drop the filter.
        if let Err(answer) = super::scope::narrow(source, view) {
            return answer_item(answer);
        }
        Self::answered(self.service.search_bytes_routed(index, source, route, None))
    }

    fn answered(result: Result<Vec<u8>, Answer>) -> Vec<u8> {
        match result {
            // The response ends with `}`; the item's status goes before it.
            Ok(mut bytes) => {
                bytes.pop();
                bytes.extend_from_slice(b",\"status\":200}");
                bytes
            }
            Err(answer) => answer_item(answer),
        }
    }
}

impl<S: BlobStore + 'static> LineSink for Items<'_, '_, '_, S> {
    type Error = RestError;

    fn part(&mut self, bytes: &[u8]) -> Result<(), RestError> {
        self.parts = true;
        if self.in_body {
            if self.body_fail.is_none()
                && let Err(e) = self.body_tokens.feed(bytes, &mut self.body)
            {
                self.body_fail = Some(e);
            }
        } else if self.header_fail.is_none()
            && let Err(e) = self.header_tokens.feed(bytes, &mut self.header)
        {
            self.header_fail = Some(e);
        }
        Ok(())
    }

    fn end_line(&mut self, _: u64) -> Result<(), RestError> {
        let parts = std::mem::take(&mut self.parts);
        if !self.in_body {
            if self.header_fail.is_none()
                && let Err(e) = self.header_tokens.finish(&mut self.header)
            {
                self.header_fail = Some(e);
            }
            self.target = match self.header_fail.take() {
                Some(e) => Err(answer_item(bad_request(e))),
                None => header_index(
                    &self.header,
                    parts,
                    self.default.as_deref(),
                    self.map.as_deref(),
                ),
            };
            self.header = Recorder::new(MAX_HEADER_BYTES);
            self.header_tokens = tokenizer();
            self.in_body = true;
            return Ok(());
        }
        if self.body_fail.is_none()
            && let Err(e) = self.body_tokens.finish(&mut self.body)
        {
            self.body_fail = Some(e);
        }
        let item = match (
            std::mem::replace(&mut self.target, Err(Vec::new())),
            self.body_fail.take(),
        ) {
            (Err(item), _) => item,
            (Ok(_), Some(e)) => answer_item(bad_request(e)),
            (Ok(header), None) => self.item(&header),
        };
        self.body = Recorder::new(MAX_RECORDED_BYTES);
        self.body_tokens = tokenizer();
        self.in_body = false;
        self.emit(&item)
    }
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Handles one `_msearch`.
    pub fn handle_msearch(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.msearch(req, resp, false)
    }

    /// Handles one `_msearch/template`.
    pub fn handle_msearch_template(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.msearch(req, resp, true)
    }

    fn msearch(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        template: bool,
    ) -> Result<(), RestError> {
        check_hints(req, template)?;
        let started = Instant::now();
        // The whole request is one task: cancelling it fails the items that
        // have not run.
        let control = super::stop::Control::new();
        let _limits = super::stop::install(&control);
        let _running = self.track(req, &control, true);
        let default = req.path_param("index").map(std::borrow::Cow::into_owned);
        let search_type = req.param("search_type");
        if let Some(text) = search_type.as_deref() {
            check_search_type(text)?;
        }
        let total_as_int = parse_flag(req.param("rest_total_hits_as_int").as_deref())?;
        let typed_keys = parse_flag(req.param("typed_keys").as_deref())?;
        let scope = self.item_scope(req)?;
        let mut items = Items::new(
            self,
            default,
            req.index_map(),
            template,
            total_as_int,
            typed_keys,
            resp,
        );
        items.scope = scope;
        items.place = req.item_place();
        let mut splitter = Splitter::new();
        let body = req.body();
        loop {
            let left = body
                .declared_length()
                .map(|n| n.saturating_sub(body.bytes_read()));
            let chunk = left.map_or(body.max_chunk(), |n| {
                usize::try_from(n).map_or(body.max_chunk(), |n| n.min(body.max_chunk()))
            });
            let more = items.bytes_after(chunk).saturating_sub(body.reserved());
            if more > 0 {
                body.reserve(more)?;
            }
            let Some(chunk) = body.next_chunk()? else {
                break;
            };
            splitter.feed(chunk, &mut items)?;
        }
        if items.parts || items.in_body {
            // A header without its body line, or a line without its newline.
            let reason = if items.parts {
                "The msearch request must be terminated by a newline [\\n]"
            } else {
                "The msearch request is missing the body line of its last header"
            };
            let e = RestError::illegal_argument(reason);
            if items.items == 0 {
                return Err(e);
            }
            items.emit(&rest_item(&e))?;
        }
        items.finish(started)
    }
}
