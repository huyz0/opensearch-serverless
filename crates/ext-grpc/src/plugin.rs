//! A gRPC plugin as the node holds every plugin: a [`NativeInstance`] whose
//! tier is `grpc`.

use oss_ext::manifest::Manifest;
use oss_ext::native::NativeInstance;
use oss_ext::{CallError, Status, Tier};

use crate::GrpcClient;

/// A plugin process whose manifest was read at load.
#[derive(Debug)]
pub struct GrpcPlugin {
    client: GrpcClient,
    manifest: Vec<u8>,
    /// The points the manifest declares; a call of another is refused here,
    /// as the other tiers refuse it, and never reaches the process.
    points: Vec<String>,
}

impl GrpcPlugin {
    /// Loads the plugin `client` reaches: one `Describe` call, the only
    /// request a load makes.
    ///
    /// # Errors
    ///
    /// The failure of the `Describe` call.
    pub fn load(client: GrpcClient) -> Result<Self, CallError> {
        let manifest = client.describe()?;
        // A manifest that does not parse declares no point; the registry
        // refuses the plugin with the parse error when it reads it.
        let points = Manifest::parse(&manifest)
            .map(|m| m.points().iter().map(|p| p.name().to_owned()).collect())
            .unwrap_or_default(); // ALLOC: at most the manifest's points, bounded by its 16 KiB.
        Ok(Self {
            client,
            manifest,
            points,
        })
    }
}

impl NativeInstance for GrpcPlugin {
    fn manifest(&self) -> Vec<u8> {
        self.manifest.clone()
    }

    fn tier(&self) -> Tier {
        Tier::Grpc
    }

    fn call(&self, point: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, CallError> {
        if !self.points.iter().any(|p| p == point) {
            return Err(CallError::from_status(Status::Unsupported, b""));
        }
        self.client.call(point, input, max_out)
    }
}
