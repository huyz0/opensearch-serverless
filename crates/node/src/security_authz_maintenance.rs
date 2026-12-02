//! The index maintenance routes (`_refresh`, `_flush`, `_forcemerge`,
//! `_cache/clear`) and the actions stock's security plugin names for them.

use oss_rest::Method;

use super::{GET_POST, Rule};

pub(super) const RULES: &[(&[Method], &str, Rule)] = &[
    (
        GET_POST,
        "/{index}/_refresh",
        Rule::Index("indices:admin/refresh"),
    ),
    (
        GET_POST,
        "/{index}/_flush",
        Rule::Index("indices:admin/flush"),
    ),
    (
        &[Method::Post],
        "/{index}/_forcemerge",
        Rule::Index("indices:admin/forcemerge"),
    ),
    (
        &[Method::Post],
        "/{index}/_cache/clear",
        Rule::Index("indices:admin/cache/clear"),
    ),
];
