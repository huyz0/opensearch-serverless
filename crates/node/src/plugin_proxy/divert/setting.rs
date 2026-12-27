//! The settings a route node of an unlisted-index cluster follows (ADR 0218
//! section 9; spec `docs/specs/unlisted-indices`).

use oss_types::settings::{IntSetting, Scope, Setting, StrSetting};

/// `serverless.stock.upstream`: the origin of the stock cluster's HTTP
/// (`http(s)://host:port`, normally an internal load balancer), to which a
/// read naming only indices this cluster does not hold, and a write to such
/// a name the stock cluster holds, are sent. Empty, the
/// default: nothing is sent, and the node is what it is without it.
pub(crate) const UPSTREAM: StrSetting = StrSetting::new(
    "serverless.stock.upstream",
    "",
    Scope::Node,
    "Origin (http(s)://host:port) of the stock cluster's HTTP, where a read naming only indices this cluster does not hold, and a write to such a name the stock cluster holds, are sent; empty sends nothing.",
)
.dynamic();

/// `serverless.stock.max_forwards`: the requests a node sends to the stock
/// cluster at once, and separately the questions it asks it at once
/// whether it holds a written name; past either, a request gets 429.
pub(crate) const MAX_FORWARDS: IntSetting = IntSetting::new(
    "serverless.stock.max_forwards",
    32,
    1,
    4_096,
    Scope::Node,
    "Requests a node sends to the stock cluster at once, and questions it asks it at once whether it holds a written name; past either, a request is answered 429.",
)
.dynamic();

/// `serverless.stock.catalog_reads_per_second`: the catalog registers a
/// node reads a second to learn whether it holds a name. A read is made
/// before the guard, so this bounds what unauthenticated requests for
/// random names cost; past it a request naming a name not yet known gets
/// 429.
pub(crate) const CATALOG_READS: IntSetting = IntSetting::new(
    "serverless.stock.catalog_reads_per_second",
    200,
    1,
    100_000,
    Scope::Node,
    "Catalog registers a node reads a second to learn whether it holds a name a request names; past it a request naming a name not yet known is answered 429.",
)
.dynamic();

/// `serverless.stock.security_check_seconds`: how long a route node trusts
/// its last look at whether the stock cluster runs the security plugin,
/// asked again at the first create after. While it does, no serverless
/// index is created (ADR 0218 section 9: security clusters wait for native
/// evaluation of its configuration).
pub(crate) const SECURITY_CHECK: IntSetting = IntSetting::new(
    "serverless.stock.security_check_seconds",
    300,
    10,
    86_400,
    Scope::Node,
    "Seconds a route node trusts its last look at whether the stock cluster runs the security plugin, while which no serverless index is created.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    UPSTREAM.setting(),
    MAX_FORWARDS.setting(),
    CATALOG_READS.setting(),
    SECURITY_CHECK.setting(),
];
