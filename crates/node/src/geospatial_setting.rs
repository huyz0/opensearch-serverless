//! Whether this node's index admin accepts a `geo_point` field in a mapping.

use oss_types::settings::{BoolSetting, IntSetting, LongSetting, Scope, Setting};

/// `serverless.geospatial.index_fields`: whether a create-index request may
/// map a `geo_point` field, which is then indexed as `LatLonPoint`s and doc
/// values and whose malformed values are refused (unless `ignore_malformed`).
/// Default `true`: a ported plugin's feature needs no flag, or one that is on.
/// Indexing adds index size and index-time work, so the figure on a geo
/// corpus is to be recorded and a result over 5% reopens the default. Off, an
/// index with one is refused as unsupported and stays on a Java writer.
pub const GEOSPATIAL_INDEX_FIELDS: BoolSetting = BoolSetting::new(
    "serverless.geospatial.index_fields",
    true,
    Scope::Node,
    "Accept the geo_point field type in a created index's mapping and index its values as points and doc values.",
);

/// `serverless.geospatial.max_buckets_per_request`: the most distinct `ip2geo`
/// table buckets one write request reads. An address in any other bucket is
/// left unannotated and counted in the bulk answer's `ip2geo_skipped`.
pub const GEOSPATIAL_MAX_BUCKETS: IntSetting = IntSetting::new(
    "serverless.geospatial.max_buckets_per_request",
    64,
    1,
    4096,
    Scope::Node,
    "The most distinct ip2geo table buckets one write request reads; addresses in other buckets are skipped and counted.",
);

/// `serverless.geospatial.max_download_bytes`: the largest datasource
/// download a node accepts.
pub const GEOSPATIAL_MAX_DOWNLOAD_BYTES: LongSetting = LongSetting::new(
    "serverless.geospatial.max_download_bytes",
    512 << 20,
    1,
    1 << 40,
    Scope::Node,
    "The most bytes one ip2geo datasource download may be; a larger one is refused.",
);

/// `serverless.geospatial.refresh_tick_seconds`: the time between refresh ticks.
pub const GEOSPATIAL_REFRESH_TICK_SECONDS: IntSetting = IntSetting::new(
    "serverless.geospatial.refresh_tick_seconds",
    3_600,
    1,
    86_400,
    Scope::Node,
    "Seconds between the ip2geo datasource refresh ticks.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    GEOSPATIAL_MAX_DOWNLOAD_BYTES.setting(),
    GEOSPATIAL_REFRESH_TICK_SECONDS.setting(),
    GEOSPATIAL_INDEX_FIELDS.setting(),
    GEOSPATIAL_MAX_BUCKETS.setting(),
];
