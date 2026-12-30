//! The settings a route node of an unlisted-index cluster follows (ADR 0218
//! section 9; spec `docs/specs/unlisted-indices`).

use oss_types::settings::{ChoiceSetting, IntSetting, Scope, Setting, StrSetting};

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
    "Catalog registers a node reads a second to learn whether it holds a name a request names; past it a request naming a name not yet known is answered 429. The node owning the stock cluster health check reads beside it at half this rate.",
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

/// `serverless.stock.forward_write_seconds`: how long after a route node
/// starts forwarding a write to the stock cluster it may still hand that
/// write's body to the connection. Past it the connection is dropped
/// before the body ends, and the client gets 504. This bounds what the
/// route node sends, not when the stock cluster receives it (kernel send
/// buffers, a slow reader): releasing an index does not rest on it alone.
/// Read once a forward, when it starts.
pub(crate) const FORWARD_WRITE: IntSetting = IntSetting::new(
    "serverless.stock.forward_write_seconds",
    300,
    1,
    3_600,
    Scope::Node,
    "Seconds after a route node starts forwarding a write to the stock cluster within which it may hand the write's body to the connection; past it the body is cut short and the client answered 504.",
)
.dynamic();

/// `serverless.stock.base`: the base path (ending in `/`) under which the
/// stock cluster's members keep their catalog, shards and settings records
/// in this cluster's object store, read by a release of a listed index.
/// Empty, the default: no index is released.
pub(crate) const STOCK_BASE: StrSetting = StrSetting::new(
    "serverless.stock.base",
    "",
    Scope::Node,
    "Base path, ending in /, of the stock cluster's members in this cluster's object store, from which a listed index is released; empty releases none.",
)
.dynamic();

/// `serverless.stock.release_claim_seconds`: how long a release's runner
/// claims it for at each renewal. Another node takes the release over,
/// when a caller asks again, only once the claim ran out; the claim gives
/// liveness, never safety, so a shorter one only resumes sooner. A copy
/// renews it once half is left, before each file; at least 150 s, more
/// than two of a release's calls to Java at their 63 s bound.
pub(crate) const RELEASE_CLAIM: IntSetting = IntSetting::new(
    "serverless.stock.release_claim_seconds",
    300,
    150,
    3_600,
    Scope::Node,
    "Seconds a release's runner claims it for at each renewal; another node takes the release over, when asked again, only once the claim ran out.",
)
.dynamic();

/// `serverless.stock.release_fence_hold_seconds`: how long a release keeps
/// the fence on Java's name after deleting Java's index, so a write a
/// route node forwarded before arrives under it, then removes it. A
/// release holds at least the wait until route nodes read its create, a
/// forwarded write's bound and a connection's retransmit tail, whatever
/// this says.
pub(crate) const FENCE_HOLD: IntSetting = IntSetting::new(
    "serverless.stock.release_fence_hold_seconds",
    1_800,
    960,
    86_400,
    Scope::Node,
    "Seconds a release keeps its fence on the stock cluster's name after deleting the stock cluster's index; at least the route nodes' wait, the forwarded write bound and 960 s.",
)
.dynamic();

/// `serverless.stock.health_check_seconds`: how often one route node of
/// the cluster compares the stock cluster's index names with this
/// cluster's catalog and reports what it finds in `_cluster/health`
/// (`serverless_warnings`). `0` checks nothing.
pub(crate) const HEALTH_CHECK: IntSetting = IntSetting::new(
    "serverless.stock.health_check_seconds",
    300,
    0,
    86_400,
    Scope::Node,
    "Seconds between one route node's checks of the stock cluster's names against this cluster's catalog, reported in cluster health; 0 checks nothing.",
)
.dynamic();

/// `serverless.stock.placeholder_warn_seconds`: how old a hybrid index
/// still listed in the stock cluster may grow before health warns of it.
/// A listed hybrid index is meant to be released, not kept.
pub(crate) const PLACEHOLDER_WARN: IntSetting = IntSetting::new(
    "serverless.stock.placeholder_warn_seconds",
    86_400,
    60,
    31_536_000,
    Scope::Node,
    "Seconds after its creation a hybrid index still listed in the stock cluster is reported in cluster health.",
)
.dynamic();

/// `serverless.stock.forward_default_pipeline`: what a route node does
/// with a write to a stock index whose `index.default_pipeline` is set.
/// Such a pipeline may change a document's `_index`, and the stock cluster
/// then writes, or auto-creates, an index the route node never named,
/// possibly one this cluster serves (a shadow, reported by health).
/// `refuse`, the default, answers 400 and the client writes through the
/// stock cluster's own endpoint; `allow` forwards it, for pipelines known
/// only to parse.
pub(crate) const FORWARD_DEFAULT_PIPELINE: ChoiceSetting = ChoiceSetting::new(
    "serverless.stock.forward_default_pipeline",
    "refuse",
    &["refuse", "allow"],
    Scope::Node,
    "Whether a route node forwards a write to a stock index whose index.default_pipeline is set (allow) or answers 400 (refuse), since such a pipeline may send documents to an index the stock cluster then creates.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    UPSTREAM.setting(),
    MAX_FORWARDS.setting(),
    CATALOG_READS.setting(),
    SECURITY_CHECK.setting(),
    FORWARD_WRITE.setting(),
    STOCK_BASE.setting(),
    RELEASE_CLAIM.setting(),
    FENCE_HOLD.setting(),
    HEALTH_CHECK.setting(),
    PLACEHOLDER_WARN.setting(),
    FORWARD_DEFAULT_PIPELINE.setting(),
];
