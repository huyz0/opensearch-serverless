//! The geospatial settings read from the environment.

/// What the geospatial features are switched and bounded by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geo {
    /// `serverless.geospatial.index_fields` (was `OSS_GEOSPATIAL_FIELDS`): accept `geo_point` in a created index's mapping.
    pub fields: bool,
    /// `serverless.geospatial.max_buckets_per_request` (was `OSS_GEOSPATIAL_MAX_BUCKETS`): the most `ip2geo` buckets a write request reads.
    pub max_buckets: usize,
    /// `serverless.geospatial.max_download_bytes` (was `OSS_GEOSPATIAL_MAX_DOWNLOAD_BYTES`): the largest datasource download.
    pub max_download_bytes: u64,
    /// `serverless.geospatial.refresh_tick_seconds` (was `OSS_GEOSPATIAL_REFRESH_TICK_SECS`): the time between refresh ticks.
    pub tick_secs: u64,
}

/// Reads the switch and the bound in its range.
pub(super) fn read(
    flag: &impl Fn(&str, &str) -> Result<bool, String>,
    bounded: &impl Fn(&str, &str, u64, u64) -> Result<u64, String>,
) -> Result<Geo, String> {
    let buckets = bounded("OSS_GEOSPATIAL_MAX_BUCKETS", "64", 1, 4096)?;
    Ok(Geo {
        fields: flag("OSS_GEOSPATIAL_FIELDS", "true")?,
        max_buckets: usize::try_from(buckets).unwrap_or(64),
        max_download_bytes: bounded("OSS_GEOSPATIAL_MAX_DOWNLOAD_BYTES", "536870912", 1, 1 << 40)?,
        tick_secs: bounded("OSS_GEOSPATIAL_REFRESH_TICK_SECS", "3600", 1, 86_400)?,
    })
}
