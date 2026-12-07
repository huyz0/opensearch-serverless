//! Resolve the C ABI's point ordinals using the plugin's own manifest.

use oss_ext::manifest::Manifest;

use crate::{Failure, Status};

/// The named entry points declared by a plugin, in manifest order.
pub struct PointNames(Manifest);

impl PointNames {
    /// Parse the plugin's manifest once, normally in `Plugin::start`.
    ///
    /// # Errors
    ///
    /// The manifest is invalid or uses an incompatible API version.
    pub fn parse(manifest: &str) -> Result<Self, Failure> {
        Manifest::parse(manifest.as_bytes())
            .map(Self)
            .map_err(|_| Failure::new(Status::InvalidArgument, "invalid plugin manifest"))
    }

    /// The manifest name of the zero-based point ordinal supplied to `Plugin::call`.
    pub fn name(&self, ordinal: u32) -> Option<&str> {
        self.0
            .points()
            .get(usize::try_from(ordinal).ok()?)
            .map(|point| point.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_names_follow_manifest_order_and_refuse_unknown_ordinals() {
        let manifest = r#"{"plugin":{"id":"demo","version":"1.0.0","api":"1.0"},
            "points":[{"name":"lifecycle","version":1},{"name":"rest","version":1}]}"#;
        let points = PointNames::parse(manifest).expect("valid manifest");
        assert_eq!(points.name(0), Some("lifecycle"));
        assert_eq!(points.name(1), Some("rest"));
        assert_eq!(points.name(2), None);
        assert_eq!(points.name(u32::MAX), None);
        assert_eq!(
            PointNames::parse("{}").err().expect("invalid").status,
            Status::InvalidArgument
        );
    }
}
