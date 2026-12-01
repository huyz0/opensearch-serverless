//! A gRPC plugin as the node holds every plugin: a [`NativeInstance`] whose
//! tier is `grpc`.

use oss_ext::CallError;
use oss_ext::Tier;
use oss_ext::native::NativeInstance;

use crate::GrpcClient;

/// A plugin process whose manifest was read at load.
#[derive(Debug)]
pub struct GrpcPlugin {
    client: GrpcClient,
    manifest: Vec<u8>,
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
        Ok(Self { client, manifest })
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
        self.client.call(point, input, max_out)
    }
}
