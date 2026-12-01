//! Loading the gRPC plugins a policy names at start: one `Describe` call
//! each, over the Unix socket the policy gives. A plugin that cannot be
//! reached is registered as one that says why, so the registry refuses that
//! plugin alone and the node still starts.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use oss_ext::manifest::{Manifest, ManifestError};
use oss_ext::native::NativeInstance;
use oss_ext::{CallError, DescriptorError, FailureKind, Status, Tier};
use oss_ext_grpc::{GrpcClient, GrpcPlugin};

use super::policy::{Policy, PolicyTier};

/// The deadline of a call when the policy states none.
const DEFAULT_DEADLINE: Duration = Duration::from_secs(5);

/// A plugin that could not be loaded: it holds the reason the registry shows.
struct Unloaded(&'static str);

impl NativeInstance for Unloaded {
    fn manifest(&self) -> Vec<u8> {
        Vec::new()
    }

    fn tier(&self) -> Tier {
        Tier::Grpc
    }

    fn read_manifest(&self) -> Result<Manifest, ManifestError> {
        Err(DescriptorError::new("socket", self.0).into())
    }

    fn call(&self, _: &str, _: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
        Err(CallError::from_status(Status::Unsupported, b""))
    }
}

fn why(e: &CallError) -> &'static str {
    match e.kind() {
        FailureKind::Unavailable => "could not be reached on its socket",
        FailureKind::Timeout => "did not answer Describe by its deadline",
        _ => "answered Describe with something that is not a manifest",
    }
}

/// Loads every gRPC plugin `policy` names, and answers the plugins to
/// register under each entry's name.
pub fn load_grpc(policy: &Policy) -> HashMap<String, Arc<dyn NativeInstance>> {
    let mut out: HashMap<String, Arc<dyn NativeInstance>> = HashMap::new();
    for entry in policy.entries() {
        if entry.tier != PolicyTier::Grpc {
            continue;
        }
        let instance: Arc<dyn NativeInstance> = match entry.socket.as_deref() {
            None => Arc::new(Unloaded("names no socket")),
            Some(socket) => {
                let deadline = entry
                    .deadline_ms
                    .map_or(DEFAULT_DEADLINE, Duration::from_millis);
                match GrpcPlugin::load(GrpcClient::new(socket, deadline)) {
                    Ok(plugin) => Arc::new(plugin),
                    Err(e) => Arc::new(Unloaded(why(&e))),
                }
            }
        };
        out.insert(entry.name.clone(), instance);
    }
    out
}
