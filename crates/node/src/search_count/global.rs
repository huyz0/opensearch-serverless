//! Selects the concrete targets of a deployment-wide Count request.

use std::time::Instant;

use oss_blob::BlobStore;
use oss_reader::dsl::SearchSource;
use oss_rest::{Exception, Meta, Request, RestError};

use super::super::alias::GLOBAL_COUNT_CANDIDATES;
use super::super::index_options::{expansion, flag};
use super::{Answer, NO_COUNT, NO_COUNT_WITH_CUTOFF, SearchService};

pub(super) struct GlobalOptions {
    open: bool,
    hidden: bool,
    allow_none: bool,
}

impl GlobalOptions {
    pub(super) fn of(req: &Request<'_>) -> Result<Self, Answer> {
        let (open, hidden) =
            expansion(req.param("expand_wildcards").as_deref()).map_err(Answer::Rest)?;
        flag(req, "ignore_unavailable", false).map_err(Answer::Rest)?;
        let allow_none = flag(req, "allow_no_indices", true).map_err(Answer::Rest)?;
        flag(req, "ignore_throttled", false).map_err(Answer::Rest)?;
        let _route = super::uri_query::route::Asked::of(req).map_err(Answer::Rest)?;
        Ok(Self {
            open,
            hidden,
            allow_none,
        })
    }
}

impl<S: BlobStore + 'static> SearchService<S> {
    pub(super) fn count_global(
        &self,
        req: &mut Request<'_>,
        source: &SearchSource,
        options: GlobalOptions,
        started: Instant,
    ) -> Result<Vec<u8>, Answer> {
        if !options.open {
            return empty(options.allow_none, source.terminate_after != 0);
        }
        let catalog = self
            .aliases
            .get()
            .ok_or_else(|| RestError::illegal_argument("this node has no deployment index catalog"))
            .map_err(Answer::Rest)?;
        let body = req.body();
        // The raw and retained names survive until the count is dispatched.
        body.reserve(GLOBAL_COUNT_CANDIDATES * (4 << 10))
            .map_err(Answer::Rest)?;
        let indexes = catalog
            .deployment_indexes(options.hidden, &body.budget())
            .map_err(Answer::Rest)?;
        if indexes.is_empty() {
            return empty(options.allow_none, source.terminate_after != 0);
        }
        self.count_many(req, &indexes, source, started)
    }
}

fn empty(allowed: bool, has_cutoff: bool) -> Result<Vec<u8>, Answer> {
    if allowed {
        // ALLOC: the short stock empty count body.
        let answer = if has_cutoff {
            NO_COUNT_WITH_CUTOFF
        } else {
            NO_COUNT
        };
        return Ok(answer.to_vec());
    }
    Err(Answer::Rest(RestError::exception(
        404,
        Exception::new(
            "index_not_found_exception",
            "no such index [_all] and no indices exist",
        )
        .with_meta("index", Meta::Str("_all".to_owned()))
        .with_meta("resource.id", Meta::Str("_all".to_owned()))
        .with_meta("resource.type", Meta::Str("index_expression".to_owned()))
        .with_meta("index_uuid", Meta::Str("_na_".to_owned())),
    )))
}
