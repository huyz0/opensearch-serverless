//! The settings a route node of an unlisted-index cluster follows (ADR 0218
//! section 9; spec `docs/specs/unlisted-indices`).

use oss_types::settings::{IntSetting, Scope, Setting, StrSetting};

/// `serverless.stock.upstream`: the origin of the stock cluster's HTTP
/// (`http(s)://host:port`, normally an internal load balancer), to which a
/// read naming only indices this cluster does not hold is sent. Empty, the
/// default: nothing is sent, and the node is what it is without it.
pub(crate) const UPSTREAM: StrSetting = StrSetting::new(
    "serverless.stock.upstream",
    "",
    Scope::Node,
    "Origin (http(s)://host:port) of the stock cluster's HTTP, where a read naming only indices this cluster does not hold is sent; empty sends nothing.",
)
.dynamic();

/// `serverless.stock.max_forwards`: the reads a node sends to the stock
/// cluster at once; past it a read gets 429.
pub(crate) const MAX_FORWARDS: IntSetting = IntSetting::new(
    "serverless.stock.max_forwards",
    32,
    1,
    4_096,
    Scope::Node,
    "Reads a node sends to the stock cluster at once; past it a read is answered 429.",
)
.dynamic();

/// `serverless.stock.catalog_reads_per_second`: the catalog registers a
/// node reads a second to learn whether it holds a name. A read is made
/// before the guard, so this bounds what unauthenticated requests for
/// random names cost; past it the request is served here, guarded and
/// refused or answered as without an upstream.
pub(crate) const CATALOG_READS: IntSetting = IntSetting::new(
    "serverless.stock.catalog_reads_per_second",
    200,
    1,
    100_000,
    Scope::Node,
    "Catalog registers a node reads a second to learn whether it holds a name a read names; past it the read is served by this node.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    UPSTREAM.setting(),
    MAX_FORWARDS.setting(),
    CATALOG_READS.setting(),
];
