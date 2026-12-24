//! `deployment`: per-deployment drain state for nodes matching attributes.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/deployment/DeploymentMetadata.java`,
//! `Deployment.java` and `DeploymentState.java` at 3.10.0.

use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::common::{read_string_map, write_string_map};
use super::value::Value;
use crate::ctx::WireCtx;
use crate::error::StateError;
use crate::map::Map;

/// One deployment (`Deployment`).
#[derive(Debug, Clone, PartialEq)]
pub struct Deployment {
    /// `DRAIN` or `FINISH`.
    pub state: String,
    /// The node attributes it applies to.
    pub node_attributes: Map<String, String>,
}

/// A state and an attribute count.
const DEPLOYMENT_MIN: usize = 2;

impl Deployment {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let state = input.string("a deployment's state")?;
        if state != "DRAIN" && state != "FINISH" {
            return Err(StateError::unsupported("a deployment's state", state));
        }
        Ok(Self {
            state,
            node_attributes: read_string_map(input, 1, "a deployment's attributes", |i| {
                Ok(i.string("a deployment's attribute")?)
            })?,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.state)?;
        write_string_map(out, &self.node_attributes, |o, v| Ok(o.string(v)?))
    }
}

/// `DeploymentMetadata`: the deployments, by id. Its diff is complete.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Deployments {
    /// The deployments.
    pub deployments: Map<String, Deployment>,
}

impl Value for Deployments {
    const NAME: &'static str = "deployment";
    const MIN_VERSION: WireVersion = WireVersion::from_id(3_090_099);

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            deployments: read_string_map(input, DEPLOYMENT_MIN, "deployments", Deployment::read)?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_string_map(out, &self.deployments, |o, d| d.write(o))
    }
}
