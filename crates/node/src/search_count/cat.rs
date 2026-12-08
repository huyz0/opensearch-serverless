//! A Count result rendered as the CAT count table.

use oss_blob::BlobStore;
use oss_rest::{JSON, Request, Response, RestError};

use super::{SearchService, send};

/// What `_cat/count` takes, as stock's cat `RestCountAction` does: the `q`
/// family, the table's options, and the hints the shell reads and ignores.
pub(super) const CAT_COUNT_PARAMS: &[&str] = &[
    "index",
    "q",
    "df",
    "default_operator",
    "analyzer",
    "analyze_wildcard",
    "lenient",
    "format",
    "v",
    "h",
    "s",
    "help",
    "local",
    "master_timeout",
    "cluster_manager_timeout",
];

const CAT_COUNT_HELP: &str = concat!(
    "epoch     | t,time                  | seconds since 1970-01-01 00:00:00\n",
    "timestamp | ts,hms,hhmmss           | time in HH:MM:SS                 \n",
    "count     | dc,docs.count,docsCount | the document count               \n",
);

fn cat_count_help(req: &Request<'_>) -> Result<bool, RestError> {
    match req.param("help").as_deref() {
        None | Some("" | "false") => Ok(false),
        Some("true") => Ok(true),
        Some(value) => {
            // ALLOC: one validation error with a bounded parameter value.
            Err(RestError::illegal_argument(format!(
                "Failed to parse value [{value}] as only [true] or [false] are allowed."
            )))
        }
    }
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// `GET /_cat/count[/{index}]`: the count `_count` answers, drawn as
    /// stock's one-row table of when it ran and how many matched.
    pub fn handle_cat_count(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        if cat_count_help(req)? {
            req.check_query_params(&[
                "index",
                "q",
                "df",
                "default_operator",
                "analyzer",
                "analyze_wildcard",
                "lenient",
                "local",
                "master_timeout",
                "cluster_manager_timeout",
            ])?;
            return resp.send(200, "text/plain; charset=UTF-8", CAT_COUNT_HELP.as_bytes());
        }
        let format = req.param("format");
        // `v` reads as the other cat tables read it.
        let verbose = req
            .param("v")
            .is_some_and(|v| !matches!(&*v, "false" | "0" | "off" | "no"));
        let columns = req.param("h");
        let sort = req.param("s");
        // An unknown column or sort key is refused before anything is read.
        oss_coordinator::cat::count::check((columns.as_deref(), sort.as_deref()))
            .map_err(RestError::illegal_argument)?;
        let body = match self.count_body(req, false)? {
            Ok(body) => body,
            Err(e) => return send(resp, &e),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let answer = oss_coordinator::cat::count::answer(
            count_in(&body),
            now,
            (format.as_deref(), verbose),
            (columns.as_deref(), sort.as_deref()),
        )
        .map_err(RestError::illegal_argument)?;
        let kind = if answer.structured {
            JSON
        } else {
            "text/plain; charset=UTF-8"
        };
        resp.send(200, kind, answer.body.as_bytes())
    }
}

/// The count a `_count` body leads with.
fn count_in(body: &[u8]) -> u64 {
    const COUNT: &[u8] = b"{\"count\":";
    body.strip_prefix(COUNT)
        .unwrap_or_default()
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .fold(0u64, |n, d| {
            n.saturating_mul(10)
                .saturating_add(u64::from(d.saturating_sub(b'0')))
        })
}
