//! The routes that read documents on their shards (`_explain`,
//! `_termvectors`, `_mtermvectors`, `_mget`) and the actions stock's security plugin
//! names for them. `/_mtermvectors` names no index in its path, so it has no
//! row and needs `all_access`.

use oss_rest::Method;

use super::{GET_POST, Rule};

pub(super) const RULES: &[(&[Method], &str, Rule)] = &[
    (GET_POST, "/_mget", Rule::Body("indices:data/read/mget")),
    (
        GET_POST,
        "/{index}/_mget",
        Rule::Body("indices:data/read/mget"),
    ),
    (
        GET_POST,
        "/{index}/_explain/{id}",
        Rule::Filtered("indices:data/read/explain"),
    ),
    (
        GET_POST,
        "/{index}/_termvectors",
        Rule::Filtered("indices:data/read/tv"),
    ),
    (
        GET_POST,
        "/{index}/_termvectors/{id}",
        Rule::Filtered("indices:data/read/tv"),
    ),
    (
        GET_POST,
        "/{index}/_mtermvectors",
        Rule::Filtered("indices:data/read/mtv"),
    ),
];
