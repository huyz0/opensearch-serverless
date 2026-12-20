//! `GET|POST [/{index}]/_analyze`: the tokens an analyzer makes of a text.
//!
//! Ported from OpenSearch 3.10 RestAnalyzeAction and TransportAnalyzeAction.
//! An index pin runs its module and never falls back to a built-in.

use std::fmt::Write as _;
use std::sync::Arc;

use lucene_analysis::{Analyzer, TokenStream};
use oss_blob::BlobStore;
use oss_rest::{Exception, JSON, Method, Request, Response, RestError, RouteError, Router};

use oss_doc::lucene::custom::{Component, inline_analyzer};

use super::{Answer, SearchService, record_body};
use crate::search_modules::native_english as native;

#[path = "search_analyze_body.rs"]
mod body;
use body::asked;

#[path = "search_analyze_explain.rs"]
mod explain;

/// `index.analyze.max_token_count`'s default.
const MAX_TOKENS: usize = 10_000;

/// The position gap of an analyzer an index holds: the mapping default.
const INDEX_POSITION_GAP: i32 = 100;

/// Built-in analyzers of OpenSearch this node does not have.
const LACKING: &[&str] = &["pattern", "fingerprint"];

/// The routes of `_analyze`, with and without an index, by GET and POST.
pub(super) fn routes<S: BlobStore + 'static>(
    router: Router,
    service: Arc<SearchService<S>>,
) -> Result<Router, RouteError> {
    let mut router = router;
    for method in [Method::Get, Method::Post] {
        for path in ["/_analyze", "/{index}/_analyze"] {
            let service = Arc::clone(&service);
            router = router.route(
                method,
                path,
                &[],
                move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                    service.handle_analyze(req, resp)
                },
            )?;
        }
    }
    Ok(router)
}

fn not_supported(what: &str) -> RestError {
    RestError::illegal_argument(format!("{what} is not supported by this node yet"))
}

fn validation(reason: &str) -> RestError {
    RestError::exception(
        400,
        Exception::new(
            "action_request_validation_exception",
            format!("Validation Failed: 1: {reason};"),
        ),
    )
}

/// Appends `s` as a JSON string.
fn push_str(out: &mut String, s: &str) {
    oss_doc::mapping::json::write_str(out, s);
}

/// Whether the open index pins an analyzer called `name`.
fn pins<S: BlobStore + 'static>(held: &super::Held<S>, name: &str) -> bool {
    held.pinned
        .as_ref()
        .is_some_and(|p| p.modules().iter().any(|(n, _)| n == name))
}

/// What a `field` is analysed with.
enum Target {
    /// An analyzer by name; none is the standard one.
    Analyzer(Option<String>),
    /// A keyword field's normalizer.
    Normalizer(String),
}

/// The analyzer or normalizer the mapping gives `field`: a text field's own,
/// a keyword field's normalizer or the keyword analyzer, the standard
/// analyzer for a field the mapping does not hold; any other type is refused.
fn field_target(mapping: &oss_reader::mapping::Mapping, field: &str) -> Result<Target, RestError> {
    use oss_reader::mapping::FieldType;
    let Some(f) = mapping.get(field) else {
        return Ok(Target::Analyzer(None));
    };
    match (&f.ty, f.normalizer.as_deref(), f.analyzer.as_deref()) {
        (_, Some(n), _) => Ok(Target::Normalizer(n.to_owned())),
        (FieldType::Keyword, None, _) => Ok(Target::Analyzer(Some("keyword".to_owned()))),
        (FieldType::Text, None, a) => Ok(Target::Analyzer(a.map(str::to_owned))),
        _ => Err(RestError::illegal_argument(format!(
            "Can't process field [{field}], Analysis requests are only supported on tokenized fields"
        ))),
    }
}

/// A pin's refusal as a search answers it: retryable, never the built-in
/// analyzer's tokens.
fn pin_refusal(why: String) -> RestError {
    RestError::exception(503, Exception::new("extension_unavailable", why))
}

/// The response being written and where in it the next token sits.
struct Emitter {
    out: String,
    last_position: i32,
    last_offset: i32,
    count: usize,
    gap: i32,
    /// What an explained token lists beyond its position; none for a plain answer.
    ext: Option<explain::Ext>,
}

impl Emitter {
    /// JSON can escape a control byte as six bytes. Explained tokens can
    /// also include a bracketed hex dump. Cover the old string and its
    /// doubled replacement during growth, plus the fixed token members.
    fn token_bytes(&self, term: &str) -> usize {
        let escaped = term.bytes().fold(0usize, |n, byte| {
            n.saturating_add(match byte {
                0..=31 => 6,
                b'"' | b'\\' => 2,
                _ => 1,
            })
        });
        let hex = if self.ext.as_ref().is_some_and(|ext| ext.wants("bytes")) {
            term.len().saturating_mul(3)
        } else {
            0
        };
        escaped
            .saturating_add(hex)
            .saturating_mul(3)
            .saturating_add(360)
    }

    /// Appends every token of one text from `stream`, then moves the
    /// position and offset past the text.
    fn stream(
        &mut self,
        stream: &mut dyn TokenStream,
        body: &mut oss_rest::Body<'_>,
    ) -> Result<(), RestError> {
        let failed = |e: lucene_analysis::AnalysisError| {
            RestError::exception(
                500,
                Exception::new("exception", format!("failed to analyze: {e}")),
            )
        };
        stream.reset().map_err(failed)?;
        while stream.increment_token().map_err(failed)? {
            let a = stream.attributes();
            let increment = a.position_increment();
            if increment > 0 {
                self.last_position = self.last_position.saturating_add(increment);
            }
            self.count = self.count.saturating_add(1);
            if self.count > MAX_TOKENS {
                return Err(RestError::exception(
                    500,
                    Exception::new(
                        "illegal_state_exception",
                        format!(
                            "The number of tokens produced by calling _analyze has exceeded the allowed maximum of [{MAX_TOKENS}]. This limit can be set by changing the [index.analyze.max_token_count] index level setting."
                        ),
                    ),
                ));
            }
            body.reserve(self.token_bytes(a.term()))?;
            if self.count > 1 {
                self.out.push(',');
            }
            self.out.push_str("{\"token\":");
            push_str(&mut self.out, a.term());
            let _ = write!(
                self.out,
                ",\"start_offset\":{},\"end_offset\":{},\"type\":",
                self.last_offset.saturating_add(a.start_offset()),
                self.last_offset.saturating_add(a.end_offset()),
            );
            push_str(&mut self.out, a.token_type());
            let _ = write!(self.out, ",\"position\":{}", self.last_position);
            if let Some(ext) = &self.ext {
                ext.write(a, &mut self.out);
            } else if a.position_length() > 1 {
                let _ = write!(self.out, ",\"positionLength\":{}", a.position_length());
            }
            self.out.push('}');
        }
        stream.end().map_err(failed)?;
        let a = stream.attributes();
        self.last_offset = self.last_offset.saturating_add(a.end_offset());
        self.last_position = self
            .last_position
            .saturating_add(a.position_increment())
            .saturating_add(self.gap);
        Ok(())
    }
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Handles one `_analyze`.
    pub fn handle_analyze(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let rec = match record_body(req) {
            Ok(rec) => rec,
            Err(Answer::Rest(e)) => return Err(e),
            Err(Answer::Search(e)) => return resp.send(e.status, JSON, &e.to_body()),
        };
        let asked = asked(&rec)?;
        if !asked.attributes.is_empty() && !asked.explain {
            return Err(validation("explain must be true when attributes are given"));
        }
        let index = req.path_param("index");
        if asked.texts.is_empty() {
            return Err(validation("text is missing"));
        }
        let max_text_bytes = asked.texts.iter().map(|s| s.len()).max().unwrap_or(0);
        let mut held = None;
        let inline = asked.tokenizer.is_some()
            || !asked.filters.is_empty()
            || !asked.char_filters.is_empty();
        let mut custom = false;
        if asked.normalizer.is_some() && (asked.analyzer.is_some() || inline) {
            return Err(RestError::illegal_argument(
                "[normalizer] cannot be given with [analyzer], [tokenizer], [filter] or [char_filter]",
            ));
        }
        // The analyzer or normalizer a `field` names, when nothing else picks one.
        let mut field_normalizer: Option<String> = None;
        let field_analyzer: Option<String> =
            if asked.analyzer.is_none() && !inline && asked.normalizer.is_none() {
                match (asked.field, index.as_deref()) {
                    (Some(field), Some(index)) => match self.open_shard(index, 0, false) {
                        Ok(h) => {
                            let target = field_target(&h.shard.meta.mapping, field)?;
                            held = Some(h);
                            match target {
                                Target::Analyzer(name) => name,
                                Target::Normalizer(name) => {
                                    field_normalizer = Some(name);
                                    None
                                }
                            }
                        }
                        Err(Answer::Rest(e)) => return Err(e),
                        Err(Answer::Search(e)) => return resp.send(e.status, JSON, &e.to_body()),
                    },
                    (Some(_), None) => {
                        return Err(RestError::illegal_argument(
                            "[field] needs an index: use /{index}/_analyze",
                        ));
                    }
                    _ => None,
                }
            } else {
                None
            };
        let normalizer = asked.normalizer.or(field_normalizer.as_deref());
        let named = asked.analyzer.or(field_analyzer.as_deref());
        if asked.explain && normalizer == Some("lowercase") {
            return Err(not_supported(
                "explain of the built-in [lowercase] normalizer",
            ));
        }
        let analyzer = match (named, index.is_some()) {
            (Some(_), _) if inline => {
                return Err(RestError::illegal_argument(
                    "[analyzer] cannot be given with [tokenizer], [filter] or [char_filter]",
                ));
            }
            (None, _) if inline => Some(
                inline_analyzer(
                    asked.tokenizer.as_ref(),
                    &asked.char_filters,
                    &asked.filters,
                )
                .map_err(|e| RestError::illegal_argument(e.message().to_owned()))?,
            ),
            (None, _) if normalizer == Some("lowercase") => Some(
                inline_analyzer(
                    Some(&Component::Name("keyword".to_owned())),
                    &[],
                    &[Component::Name("lowercase".to_owned())],
                )
                .map_err(|e| RestError::illegal_argument(e.message().to_owned()))?,
            ),
            (None, _) if normalizer.is_some() => {
                let name = normalizer.unwrap_or_default();
                let Some(index) = index.as_deref() else {
                    return Err(RestError::illegal_argument(format!(
                        "failed to find normalizer [{name}]"
                    )));
                };
                match held
                    .take()
                    .map_or_else(|| self.open_shard(index, 0, false), Ok)
                {
                    Ok(h)
                        if h.shard
                            .meta
                            .analysis
                            .registry()
                            .is_some_and(|r| r.normalizer(name).is_some()) =>
                    {
                        held = Some(h);
                        custom = true;
                        None
                    }
                    Ok(_) => {
                        return Err(RestError::illegal_argument(format!(
                            "failed to find normalizer [{name}]"
                        )));
                    }
                    Err(Answer::Rest(e)) => return Err(e),
                    Err(Answer::Search(e)) => return resp.send(e.status, JSON, &e.to_body()),
                }
            }
            (None | Some("standard"), _) => Some(Analyzer::standard(None)),
            (Some("keyword"), _) => Some(Analyzer::keyword()),
            (Some(name), false) if native::supports(name) => {
                Some(native::make_with(name, max_text_bytes, |bytes| {
                    req.body().reserve(bytes)
                })?)
            }
            (Some(name), _) if LACKING.contains(&name) => {
                return Err(not_supported(&format!("the [{name}] analyzer")));
            }
            (Some(name), false) => {
                return Err(RestError::illegal_argument(format!(
                    "failed to find global analyzer [{name}]"
                )));
            }
            // An index's own pin is not found by name until its shard is
            // open and holds the module.
            (Some(name), true) => {
                match held.take().map_or_else(
                    || self.open_shard(index.as_deref().unwrap_or_default(), 0, false),
                    Ok,
                ) {
                    Ok(h) if pins(&h, name) => {
                        held = Some(h);
                        None
                    }
                    Ok(h)
                        if h.shard
                            .meta
                            .analysis
                            .registry()
                            .is_some_and(|r| r.get(name).is_some()) =>
                    {
                        held = Some(h);
                        custom = true;
                        None
                    }
                    Ok(h) if native::supports(name) => {
                        held = Some(h);
                        Some(native::make_with(name, max_text_bytes, |bytes| {
                            req.body().reserve(bytes)
                        })?)
                    }
                    Ok(_) => {
                        return Err(RestError::illegal_argument(format!(
                            "failed to find analyzer [{name}]"
                        )));
                    }
                    Err(Answer::Rest(e)) => return Err(e),
                    Err(Answer::Search(e)) => return resp.send(e.status, JSON, &e.to_body()),
                }
            }
        };
        if let (Some(index), None) = (&index, &held) {
            match self.open_shard(index, 0, false) {
                Ok(_) => {}
                Err(Answer::Rest(e)) => return Err(e),
                Err(Answer::Search(e)) => return resp.send(e.status, JSON, &e.to_body()),
            }
        }
        let gap = if index.is_some() {
            INDEX_POSITION_GAP
        } else {
            0
        };
        if asked.explain {
            let staged = if inline {
                Some(
                    oss_doc::lucene::custom::staged_inline(
                        asked.tokenizer.as_ref(),
                        &asked.char_filters,
                        &asked.filters,
                    )
                    .map_err(|e| RestError::illegal_argument(e.message().to_owned()))?,
                )
            } else {
                held.as_ref()
                    .filter(|_| custom)
                    .and_then(|h| h.shard.meta.analysis.registry())
                    .zip(normalizer.or(named))
                    .and_then(|(r, name)| {
                        if normalizer.is_some() {
                            r.staged_normalizer(name)
                        } else {
                            r.staged(name)
                        }
                    })
            };
            if let Some(staged) = staged {
                let detail =
                    explain::detail(&staged, &asked.texts, (gap, &asked.attributes), req.body())?;
                return resp.send(200, JSON, detail.as_bytes());
            }
        }
        let body = req.body();
        let label = named.unwrap_or("standard");
        // ALLOC: the response, each token's bytes reserved as it is added.
        let mut out = Emitter {
            out: if asked.explain {
                let mut head =
                    String::from("{\"detail\":{\"custom_analyzer\":false,\"analyzer\":{\"name\":");
                push_str(&mut head, label);
                head.push_str(",\"tokens\":[");
                head
            } else {
                String::from("{\"tokens\":[")
            },
            last_position: -1,
            last_offset: 0,
            count: 0,
            gap,
            ext: asked.explain.then(|| explain::Ext {
                attributes: asked.attributes.clone(),
                keyword: label == "english",
            }),
        };
        let failed = |e: lucene_analysis::AnalysisError| {
            RestError::exception(
                500,
                Exception::new("exception", format!("failed to analyze: {e}")),
            )
        };
        let by_name = || {
            held.as_ref()
                .filter(|_| custom)
                .and_then(|h| h.shard.meta.analysis.registry())
                .zip(normalizer.or(named))
                .and_then(|(r, name)| {
                    if normalizer.is_some() {
                        r.normalizer(name)
                    } else {
                        r.get(name)
                    }
                })
        };
        for text in &asked.texts {
            if let Some(analyzer) = analyzer.as_ref().or_else(by_name) {
                let mut stream = analyzer.token_stream("", text).map_err(failed)?;
                out.stream(&mut stream, body)?;
                stream.close().map_err(failed)?;
                out.last_offset = out.last_offset.saturating_add(analyzer.offset_gap());
            } else if let (Some(held), Some(name)) = (&held, named) {
                // A pin never falls back: a refusal is the search's own.
                let tokens = held
                    .pinned
                    .as_deref()
                    .map_or_else(
                        || {
                            Err(format!(
                                "extension_unavailable: no analyzer [{name}] is loaded"
                            ))
                        },
                        |p| p.tokens(name, text),
                    )
                    .map_err(pin_refusal)?;
                let mut stream = oss_reader::pinned::ListStream::new(tokens);
                out.stream(&mut stream, body)?;
            }
        }
        let mut out = out.out;
        out.push_str(if asked.explain { "]}}}" } else { "]}" });
        resp.send(200, JSON, out.as_bytes())
    }
}
