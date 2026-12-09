//! The notifications plugin's routes and the actions its security plugin names
//! for them. The handlers read and write the plugin's own configuration
//! documents and no caller's index, so the cluster action is the whole check.
//! The test send (`/feature/test/{id}`) makes an outbound call and stays
//! `all_access`.

use oss_rest::Method;

use super::Rule;

const CREATE: Rule = Rule::Cluster("cluster:admin/opensearch/notifications/configs/create");
const UPDATE: Rule = Rule::Cluster("cluster:admin/opensearch/notifications/configs/update");
const DELETE: Rule = Rule::Cluster("cluster:admin/opensearch/notifications/configs/delete");
const GET: Rule = Rule::Cluster("cluster:admin/opensearch/notifications/configs/get");

pub(super) const RULES: &[(&[Method], &str, Rule)] = &[
    (&[Method::Post], "/_plugins/_notifications/configs", CREATE),
    (&[Method::Get], "/_plugins/_notifications/configs", GET),
    (
        &[Method::Delete],
        "/_plugins/_notifications/configs",
        DELETE,
    ),
    (&[Method::Get], "/_plugins/_notifications/configs/{id}", GET),
    (
        &[Method::Put],
        "/_plugins/_notifications/configs/{id}",
        UPDATE,
    ),
    (
        &[Method::Delete],
        "/_plugins/_notifications/configs/{id}",
        DELETE,
    ),
    (
        &[Method::Get],
        "/_plugins/_notifications/features",
        Rule::Cluster("cluster:admin/opensearch/notifications/features"),
    ),
    (
        &[Method::Get],
        "/_plugins/_notifications/channels",
        Rule::Cluster("cluster:admin/opensearch/notifications/channels/get"),
    ),
];
