//! Which coordination a node runs, chosen once at start: the `coordination`
//! seam (ADR 0197, ADR 0218 "A node is a composition of planes").
//!
//! `serverless` (the default) runs the serverless node the binary passes
//! in, unchanged. `stock` joins a stock OpenSearch cluster as a member
//! holding no data; it is built only with the `stock` feature, and a build
//! without it refuses the start naming the feature. This module is the one
//! place that names the choice; the rest of the node never asks which one
//! runs. Stock-mode code lives in `crates/node/src/stock/`, declared from
//! here, so the choice and the code it builds sit behind this one module.

use std::process::ExitCode;
use std::sync::Arc;

use oss_types::provider::{Constructor, ProviderError, Scope, Seam};
use oss_types::settings::{ChoiceSetting, Scope as SettingScope};

use crate::boot::persisted::node_settings::NodeSettings;

#[cfg(test)]
mod tests;

/// `serverless.node.coordination`: a node-local boot value, read through
/// `names.tsv` like the node's other boot values, so it is not in the
/// cluster settings registry.
pub const COORDINATION_SETTING: ChoiceSetting = ChoiceSetting::new(
    "serverless.node.coordination",
    "serverless",
    &["serverless", "stock"],
    SettingScope::Node,
    "Which coordination the node runs: serverless (the default) or stock, which joins a stock OpenSearch cluster. Read at node start.",
);

/// The serverless node's own start, passed in by the binary that owns it.
pub type ServerlessMain = fn(&NodeSettings) -> ExitCode;

/// What a provider is built from: what the binary hands the seam.
pub struct Start {
    /// The serverless node's start.
    pub serverless: ServerlessMain,
}

/// A coordination the node can run.
pub trait Profile: Send + Sync {
    /// Runs the node until it stops, and answers the process's exit status.
    fn run(&self, settings: &NodeSettings) -> ExitCode;
}

struct Serverless(ServerlessMain);

impl Profile for Serverless {
    fn run(&self, settings: &NodeSettings) -> ExitCode {
        (self.0)(settings)
    }
}

fn serverless(start: &Start) -> Result<Arc<dyn Profile>, String> {
    Ok(Arc::new(Serverless(start.serverless)))
}

#[cfg(feature = "stock")]
#[path = "../stock/mod.rs"]
pub(crate) mod stock;

#[cfg(feature = "stock")]
fn stock(_: &Start) -> Result<Arc<dyn Profile>, String> {
    Ok(Arc::new(stock::Member))
}

#[cfg(not(feature = "stock"))]
const PROVIDERS: &[(&str, Constructor<Start, dyn Profile>)] = &[("serverless", serverless)];

#[cfg(feature = "stock")]
const PROVIDERS: &[(&str, Constructor<Start, dyn Profile>)] =
    &[("serverless", serverless), ("stock", stock)];

/// The coordination seam.
pub const COORDINATION: Seam<Start, dyn Profile> = Seam::new(
    "coordination",
    "OSS_NODE_COORDINATION",
    Scope::Bootstrap,
    "serverless",
    PROVIDERS,
);

/// The profile `settings` name, or why the node cannot start.
///
/// # Errors
///
/// A name that is not a coordination, or `stock` in a build without the
/// `stock` feature.
pub fn chosen(settings: &NodeSettings, main: ServerlessMain) -> Result<Arc<dyn Profile>, String> {
    let name = settings
        .get(COORDINATION.row().setting_key)
        .unwrap_or_default();
    build(&name, main)
}

fn build(name: &str, main: ServerlessMain) -> Result<Arc<dyn Profile>, String> {
    let name = match name.trim() {
        "" => "serverless",
        name => name,
    };
    let start = Start { serverless: main };
    COORDINATION.build(name, &start).map_err(|e| match e {
        ProviderError::Unknown { .. } if name == "stock" => {
            "[serverless.node.coordination] is stock, but this build has no stock feature: build oss-node with --features stock".to_owned()
        }
        ProviderError::Unknown { .. } => format!(
            "[serverless.node.coordination] is [{name}], which is not one of {}",
            COORDINATION_SETTING.choices().join(", ")
        ),
        other => format!("[serverless.node.coordination]: {other}"),
    })
}

/// Runs the node the settings choose.
pub fn run(settings: &NodeSettings, main: ServerlessMain) -> Result<ExitCode, String> {
    Ok(chosen(settings, main)?.run(settings))
}
