//! The geospatial settings read from the environment.

/// What the geospatial features are switched and bounded by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geo {
    /// `OSS_GEOSPATIAL_FIELDS`: accept `geo_point` in a created index's mapping.
    pub fields: bool,
    /// `OSS_GEOSPATIAL_MAX_BUCKETS`: the most `ip2geo` buckets a write request reads.
    pub max_buckets: usize,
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
    })
}
