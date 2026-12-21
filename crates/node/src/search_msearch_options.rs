//! URL options shared by regular and template multi-search.
use oss_rest::{Request, RestError};

/// Scheduling hints are validated but do not raise concurrency: a node runs the items one at a
/// time on one serving path, has no throttled index, and refuses an item's
/// pattern, so `ignore_throttled`, `allow_no_indices` and `expand_wildcards`
/// change nothing.
pub(super) const MSEARCH_PARAMS: &[&str] = &[
    "rest_total_hits_as_int",
    "typed_keys",
    "search_type",
    "max_concurrent_searches",
    "ccs_minimize_roundtrips",
    "ignore_throttled",
    "allow_no_indices",
    "expand_wildcards",
    "max_concurrent_shard_requests",
    "pre_filter_shard_size",
];

/// RestMultiSearchAction validates these before dispatch. Templates only
/// accept the limit on searches.
pub(super) fn check_hints(req: &Request<'_>, template: bool) -> Result<(), RestError> {
    for (name, reason) in [
        (
            "max_concurrent_searches",
            "maxConcurrentSearchRequests must be positive",
        ),
        (
            "max_concurrent_shard_requests",
            "maxConcurrentShardRequests must be >= 1",
        ),
        ("pre_filter_shard_size", "preFilterShardSize must be >= 1"),
    ] {
        if let Some(raw) = req.param(name) {
            if template && name != "max_concurrent_searches" {
                // ALLOC: the path and one fixed option.
                return Err(RestError::illegal_argument(format!(
                    "request [{}] contains unrecognized parameter: [{name}]",
                    req.raw_path()
                )));
            }
            // ALLOC: one bounded URI value in the parse error.
            let limit = raw.parse::<i32>().map_err(|_| {
                RestError::illegal_argument(format!(
                    "Failed to parse int parameter [{name}] with value [{raw}]"
                ))
            })?;
            if limit < 1 {
                return Err(RestError::illegal_argument(reason));
            }
        }
    }
    Ok(())
}
