//! The routes that continue or release a scroll or a point in time by id.
//! The id names the view and its index, never the caller's scope: each
//! continuation checks the caller against the id's index with the current
//! roles ([ADR 0150](../../../docs/adr/0150-authorization-by-resolved-names-and-per-item-checks.md)),
//! so the route itself needs only the stock cluster action. Listing or
//! clearing every view (`_all`) stays `all_access`.

use oss_rest::Method;

use super::{GET_POST, Rule};

const DELETE: &[Method] = &[Method::Delete];

pub(super) const RULES: &[(&[Method], &str, Rule)] = &[
    (
        GET_POST,
        "/_search/scroll",
        Rule::Cluster("indices:data/read/scroll"),
    ),
    (
        GET_POST,
        "/_search/scroll/{scroll_id}",
        Rule::Cluster("indices:data/read/scroll"),
    ),
    (
        DELETE,
        "/_search/scroll",
        Rule::Cluster("indices:data/read/scroll/clear"),
    ),
    (
        DELETE,
        "/_search/scroll/{scroll_id}",
        Rule::Cluster("indices:data/read/scroll/clear"),
    ),
    (
        DELETE,
        "/_search/point_in_time",
        Rule::Cluster("indices:data/read/point_in_time/delete"),
    ),
    (
        DELETE,
        "/_search/point_in_time/{id}",
        Rule::Cluster("indices:data/read/point_in_time/delete"),
    ),
    (
        DELETE,
        "/_pit/{id}",
        Rule::Cluster("indices:data/read/point_in_time/delete"),
    ),
    // Each `_msearch` item is checked by name and carries its own scope.
    (
        GET_POST,
        "/_msearch",
        Rule::Cluster("indices:data/read/msearch"),
    ),
    (
        GET_POST,
        "/{index}/_msearch",
        Rule::Cluster("indices:data/read/msearch"),
    ),
    // A search that names no index names a point in time; its index is
    // checked when the view is read.
    (GET_POST, "/_search", Rule::Body("indices:data/read/search")),
];
