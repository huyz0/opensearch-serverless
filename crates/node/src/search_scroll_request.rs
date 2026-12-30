//! What a scroll's requests carry: the ids and keep-alive of a next page
//! or a clear, and the search a page runs from the body the id holds.

use oss_doc::mapping::json::{Json, parse};
use oss_reader::dsl::sort::SortKey;
use oss_reader::dsl::{MAX_RECORDED_BYTES, Recorder, SearchSource, source};
use oss_rest::Request;

use super::scope::ReadView;
use super::scroll_id::ScrollState;
use super::{Answer, bad_request};

/// A body read as it streams in, its growth reserved first; a body over
/// `max` bytes is refused with `too_big`.
pub(super) fn read_body(
    req: &mut Request<'_>,
    max: usize,
    too_big: &'static str,
) -> Result<Vec<u8>, oss_rest::RestError> {
    let body = req.body();
    let mut out: Vec<u8> = Vec::new();
    loop {
        let more = out
            .len()
            .saturating_add(body.max_chunk())
            .saturating_sub(body.reserved());
        body.reserve(more)?;
        let Some(next) = body.next_chunk()? else {
            break;
        };
        if out.len().saturating_add(next.len()) > max {
            return Err(oss_rest::RestError::illegal_argument(too_big));
        }
        // ALLOC: the body so far, at most `max`, reserved above.
        out.extend_from_slice(next);
    }
    Ok(out)
}

/// A boolean parameter as `Booleans.parseBoolean` reads it: absent is
/// false, and anything but `false`, `0`, `off` and `no` is true.
pub(super) fn flag(req: &Request<'_>, name: &str) -> bool {
    req.param(name)
        .is_some_and(|v| !matches!(&*v, "false" | "0" | "off" | "no"))
}

fn illegal(reason: impl Into<String>) -> Answer {
    Answer::Rest(oss_rest::RestError::illegal_argument(reason))
}

/// The largest body of a next page or a clear: the ids it names.
const MAX_REQUEST_BYTES: usize = 64 * 1024;

/// `Cannot parse scroll id`, the Java's words for text that is no id.
pub(super) fn cannot_parse() -> Answer {
    illegal("Cannot parse scroll id")
}

/// The scroll ids and the keep-alive a next page or a clear names: from the
/// path, the URL or the body (`scroll_id` a string or an array, `scroll`);
/// and the body as read, to send on to the cluster that holds the view.
pub(super) fn scroll_request(req: &mut Request<'_>) -> Result<Named, Answer> {
    let mut keep = req.param("scroll").map(|v| v.into_owned());
    // ALLOC: the ids named, at most what the body bound holds.
    let mut ids: Vec<String> = Vec::new();
    if let Some(named) = req
        .path_param("scroll_id")
        .or_else(|| req.param("scroll_id"))
    {
        ids.extend(
            named
                .split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        );
    }
    let body = read_body(
        req,
        MAX_REQUEST_BYTES,
        "a scroll request's body may be at most 64KiB",
    )
    .map_err(Answer::Rest)?;
    if !body.iter().all(u8::is_ascii_whitespace) {
        let json = parse(&body).map_err(|e| illegal(e.reason))?;
        let Json::Obj(members) = json else {
            return Err(illegal("a scroll request's body is an object"));
        };
        for (key, value) in members {
            match (key.as_str(), value) {
                ("scroll_id", Json::Str(id)) => ids.push(id),
                ("scroll_id", Json::Arr(items)) => {
                    for item in items {
                        let Json::Str(id) = item else {
                            return Err(illegal("[scroll_id] holds strings"));
                        };
                        ids.push(id);
                    }
                }
                ("scroll", Json::Str(v)) => keep = Some(v),
                (other, _) => {
                    // ALLOC: error path; one message.
                    return Err(illegal(format!(
                        "Unknown parameter [{other}] in request body or parameter is of the wrong type"
                    )));
                }
            }
        }
    }
    if ids.is_empty() {
        return Err(illegal("request is missing scroll ID"));
    }
    Ok((ids, keep, body))
}

/// The scroll ids, the keep-alive and the body of a next page or a clear.
type Named = (Vec<String>, Option<String>, Vec<u8>);

/// The body recorded, its growth reserved first.
fn record(req: &mut Request<'_>, bytes: &[u8]) -> Result<Recorder, Answer> {
    let mut rec = Recorder::new(MAX_RECORDED_BYTES);
    let body = req.body();
    let more = rec.bytes_after(bytes.len()).saturating_sub(body.reserved());
    if more > 0 {
        body.reserve(more).map_err(Answer::Rest)?;
    }
    let mut tokenizer = source::tokenizer();
    tokenizer.feed(bytes, &mut rec).map_err(bad_request)?;
    tokenizer.finish(&mut rec).map_err(bad_request)?;
    Ok(rec)
}

/// The search a page runs: the scroll's body, checked and narrowed to the
/// caller's view, in `_seq_no` order, `size` hits (the body's when none),
/// no total.
pub(super) fn page_source(
    req: &mut Request<'_>,
    view: Option<&ReadView>,
    state: &ScrollState,
    size: Option<u32>,
) -> Result<SearchSource, Answer> {
    let rec = record(req, &state.body)?;
    let guard = match view {
        Some(view) => view.check(&rec, req)?,
        None => None,
    };
    let mut source = SearchSource::parse(&rec).map_err(bad_request)?;
    source.source.guard = guard;
    refuse_unscrollable(&source)?;
    if let Some(size) = size {
        source.size = usize::try_from(size).unwrap_or(usize::MAX);
    }
    source.sort = vec![SortKey::Field {
        // ALLOC: one sort key a page.
        field: "_seq_no".to_owned(),
        ascending: true,
        nested: None,
        options: Default::default(),
    }];
    source.track_total_hits = None;
    source.total_as_int = state.as_int;
    source.set_now(state.now);
    super::scope::narrow(&mut source, view)?;
    Ok(source)
}

/// Whether a scroll asks for `dfs_query_then_fetch`: it runs as
/// `query_then_fetch` over one shard, as stock runs it, and is refused over
/// several once the view says how many.
pub(super) fn asks_dfs(req: &Request<'_>) -> Result<bool, Answer> {
    match req.param("search_type").as_deref() {
        None | Some("query_then_fetch") => Ok(false),
        Some("dfs_query_then_fetch") => Ok(true),
        // ALLOC: error path; one message.
        Some(other) => Err(illegal(format!("No search type for [{other}]"))),
    }
}

/// Refuses what a scroll does not read the same way page after page.
fn refuse_unscrollable(source: &SearchSource) -> Result<(), Answer> {
    let refused = if source.from != 0 {
        Some("[from] cannot be used with scroll")
    } else if !source.aggs.is_empty() || !source.pipelines.is_empty() {
        Some("aggregations are not supported with scroll here; run them in a search of their own")
    } else if !source.search_after.is_empty() {
        Some("[search_after] cannot be used with scroll")
    } else if let Some(reason) = source
        .slice
        .as_ref()
        .and_then(|s| s.too_many("max_slices_per_scroll"))
    {
        return Err(illegal(reason));
    } else if source.pit.is_some() {
        Some("[pit] cannot be used with scroll")
    } else if source.collapse.is_some() {
        Some("cannot use [collapse] in a scroll context")
    } else if !source.rescore.is_empty() {
        Some("cannot use [rescore] in a scroll context")
    } else if source.terminate_after != 0 {
        Some("[terminate_after] cannot be used with scroll here: a page cut short would skip the rest of its shard")
    } else if source.search_pipeline.is_some() {
        Some("[search_pipeline] cannot be used with scroll here")
    } else if source.suggest.is_some() {
        Some("[suggest] cannot be used with scroll here; run it in a search of its own")
    } else if !source.sort.iter().all(|key| {
        matches!(key, SortKey::Field { field, ascending: true, nested: None, .. } if field == "_doc")
    }) {
        Some(
            "a scroll here returns hits in index order (sort [_doc]); sort the hits yourself, or search_after over a point in time",
        )
    } else {
        None
    };
    refused.map_or(Ok(()), |why| Err(illegal(why)))
}
