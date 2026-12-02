//! The routes that read one document on its shard (`_explain`,
//! `_termvectors`) and the actions stock's security plugin names for them.

use oss_rest::Method;

use super::{GET_POST, Rule};

pub(super) const RULES: &[(&[Method], &str, Rule)] = &[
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
];
