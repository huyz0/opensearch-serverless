//! The URL parameters of a delete or update by query that shape its search:
//! `q` with `df`, `analyzer`, `analyze_wildcard`, `lenient` and
//! `default_operator` is one `query_string` query
//! (`RestActions.urlParamsToQueryBuilder`) that replaces the body's query, and
//! `size` is `max_docs`. The others stock reads for the scroll it runs
//! (`scroll`, `request_cache`, `stats`, ...) have nothing to do here and are
//! only accepted. `routing` narrows the shards the search visits (see
//! [`shards`]).

use oss_doc::mapping::json::Json;
use oss_rest::{Request, RestError};

/// What a delete or update by query takes besides a reindex's parameters.
pub(super) const PARAMS: &[&str] = &[
    "conflicts",
    "max_docs",
    "refresh",
    "wait_for_completion",
    "scroll_size",
    "timeout",
    "slices",
    "requests_per_second",
    "q",
    "df",
    "analyzer",
    "analyze_wildcard",
    "lenient",
    "default_operator",
    "size",
    "scroll",
    "search_type",
    "request_cache",
    "expand_wildcards",
    "ignore_unavailable",
    "allow_no_indices",
    "ignore_throttled",
    "stats",
    "search_timeout",
    "routing",
    "preference",
    "sort",
];

fn boolean(req: &Request<'_>, name: &str) -> Result<Option<bool>, RestError> {
    match req.param(name).as_deref() {
        None => Ok(None),
        Some("true") => Ok(Some(true)),
        Some("false") => Ok(Some(false)),
        Some(other) => Err(RestError::illegal_argument(format!(
            // ALLOC: error path; one message.
            "Failed to parse value [{other}] as only [true] or [false] are allowed."
        ))),
    }
}

/// The query `q` and its companions make, as JSON text; nothing without `q`.
pub(super) fn query(req: &Request<'_>) -> Result<Option<String>, RestError> {
    let Some(q) = req.param("q") else {
        return Ok(None);
    };
    // ALLOC: the members of one query, at most the six this reads.
    let mut members = vec![("query".to_owned(), Json::Str(q.into_owned()))];
    for (param, key) in [("df", "default_field"), ("analyzer", "analyzer")] {
        if let Some(value) = req.param(param) {
            members.push((key.to_owned(), Json::Str(value.into_owned())));
        }
    }
    let wildcard = boolean(req, "analyze_wildcard")?.unwrap_or(false);
    members.push(("analyze_wildcard".to_owned(), Json::Bool(wildcard)));
    if let Some(lenient) = boolean(req, "lenient")? {
        members.push(("lenient".to_owned(), Json::Bool(lenient)));
    }
    if let Some(operator) = req.param("default_operator") {
        members.push((
            "default_operator".to_owned(),
            Json::Str(operator.into_owned()),
        ));
    }
    // ALLOC: the one wrapping member.
    let query = Json::Obj(vec![("query_string".to_owned(), Json::Obj(members))]);
    Ok(Some(query.to_json()))
}

/// `size`, which stock reads as `max_docs`.
pub(super) fn size(req: &Request<'_>) -> Result<Option<i64>, RestError> {
    req.param("size")
        .map(|text| {
            text.parse::<i64>().map_err(|_| {
                // ALLOC: error path; one message.
                RestError::illegal_argument(format!(
                    "Failed to parse int parameter [size] with value [{text}]"
                ))
            })
        })
        .transpose()
}

/// Refuses a value of a parameter this node only accepts when it asks for what
/// it does anyway.
pub(super) fn check_no_effect(req: &Request<'_>) -> Result<(), RestError> {
    if let Some(kind) = req.param("search_type")
        && kind != "query_then_fetch"
        && kind != "dfs_query_then_fetch"
    {
        // ALLOC: error path; one message.
        return Err(RestError::illegal_argument(format!(
            "No search type for [{kind}]"
        )));
    }
    if let Some(expand) = req.param("expand_wildcards")
        && expand != "open"
    {
        // ALLOC: error path; one message.
        return Err(RestError::illegal_argument(format!(
            "[expand_wildcards] [{expand}] is not supported by this node: a by-query request names one concrete index"
        )));
    }
    Ok(())
}

/// The shards a delete or update by query visits: every live one of `info`,
/// or, with `routing` values, only the shards those values route to
/// (`OperationRouting.searchShards`; an index whose routing cannot tell visits
/// them all).
pub(super) fn shards(info: &oss_writer::bulk::IndexInfo, routing: Option<&str>) -> Vec<u32> {
    let values = oss_cluster::routing::search_routings(routing);
    if values.is_empty() {
        return info.live_shards();
    }
    info.routing()
        .ok()
        .and_then(|r| r.shards_for_search(&values))
        // ALLOC: one number per shard routed to, at most the index's.
        .map_or_else(|| info.live_shards(), |set| set.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_writer::bulk::IndexInfo;

    fn info(shards: u32, partition_size: u32) -> IndexInfo {
        IndexInfo {
            name: "i".into(),
            uuid: "u".into(),
            shards,
            layout: None,
            partition_size,
            routing_shards: shards,
            routing_required: false,
            default_pipeline: None,
            final_pipeline: None,
            write_block: Default::default(),
            read_block: false,
            split_max_bytes: None,
            min_copies: None,
            spare: None,
            copy_gate: None,
            quorum_logged: false,
            caps: oss_format::EngineCaps::HYBRID,
            merge: Default::default(),
        }
    }

    fn routed(info: &IndexInfo, value: &str) -> u32 {
        info.routing()
            .expect("routes")
            .shard_for(value, Some(value))
            .expect("shard")
    }

    #[test]
    fn no_routing_visits_every_shard() {
        let i = info(8, 1);
        let all: Vec<u32> = (0..8).collect();
        assert_eq!(shards(&i, None), all);
        assert_eq!(shards(&i, Some("")), all);
        assert_eq!(shards(&i, Some(",,")), all);
    }

    #[test]
    fn routing_values_visit_the_shards_they_route_to() {
        let i = info(8, 1);
        let mut want = vec![routed(&i, "a"), routed(&i, "b")];
        want.sort_unstable();
        want.dedup();
        assert_eq!(shards(&i, Some("a")), vec![routed(&i, "a")]);
        assert_eq!(shards(&i, Some("a,b,a")), want);
        assert!(shards(&i, Some("a")).len() < 8);
    }

    #[test]
    fn a_routing_partition_visits_every_shard() {
        let i = info(8, 2);
        assert_eq!(shards(&i, Some("a")), (0..8).collect::<Vec<u32>>());
    }
}
