//! `weighted_shard_routing`: search traffic weights by awareness attribute,
//! and `decommissionedAttribute`: the awareness value being decommissioned.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/WeightedRoutingMetadata.java`,
//! `cluster/routing/WeightedRouting.java`,
//! `cluster/decommission/DecommissionAttributeMetadata.java` and
//! `cluster/decommission/DecommissionAttribute.java` at 3.10.0.

use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::value::Value;
use crate::ctx::WireCtx;
use crate::error::StateError;
use crate::wire::generic::GenericValue;

/// 2.4.0, when both customs were added.
const V_2_4_0: WireVersion = WireVersion::from_id(2_040_099);

/// `WeightedRoutingMetadata`: the attribute, its values' weights (a
/// generic map of doubles) and the metadata's version.
///
/// Java reads the fields only when bytes remain, but always writes them:
/// a weight reset is an empty attribute and an empty map, never an empty
/// custom. Inside a state bytes always remain, so they are always read.
#[derive(Debug, Clone, PartialEq)]
pub struct WeightedRouting {
    /// The awareness attribute (`zone`).
    pub attribute: String,
    /// Each value's weight.
    pub weights: GenericValue,
    /// The version the weights API checks.
    pub version: i64,
}

impl Value for WeightedRouting {
    const NAME: &'static str = "weighted_shard_routing";
    const MIN_VERSION: WireVersion = V_2_4_0;

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        let attribute = input.string("a weighted routing's attribute")?;
        let weights = GenericValue::read(input)?;
        if !matches!(weights, GenericValue::Map { .. }) {
            return Err(StateError::malformed(
                "a weighted routing's weights",
                "weights are a map",
            ));
        }
        Ok(Self {
            attribute,
            weights,
            version: input.long("a weighted routing's version")?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        out.string(&self.attribute)?;
        self.weights.write(out)?;
        Ok(out.long(self.version)?)
    }
}

/// The statuses a decommission moves through (`DecommissionStatus`).
const STATUSES: [&str; 5] = ["init", "draining", "in_progress", "successful", "failed"];

/// `DecommissionAttributeMetadata`: which attribute value is being
/// decommissioned, how far, and by which request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decommission {
    /// The awareness attribute (`zone`).
    pub attribute: String,
    /// Its value being decommissioned.
    pub value: String,
    /// The status, one of `DecommissionStatus`'s names.
    pub status: String,
    /// The request's id.
    pub request_id: String,
}

impl Value for Decommission {
    const NAME: &'static str = "decommissionedAttribute";
    const MIN_VERSION: WireVersion = V_2_4_0;

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        let attribute = input.string("a decommission's attribute")?;
        let value = input.string("a decommission's value")?;
        let status = input.string("a decommission's status")?;
        if !STATUSES.contains(&status.as_str()) {
            return Err(StateError::unsupported("a decommission's status", status));
        }
        Ok(Self {
            attribute,
            value,
            status,
            request_id: input.string("a decommission's request id")?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        out.string(&self.attribute)?;
        out.string(&self.value)?;
        out.string(&self.status)?;
        Ok(out.string(&self.request_id)?)
    }
}
