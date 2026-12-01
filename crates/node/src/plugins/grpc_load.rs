//! Loading the gRPC plugins a policy names at start: one `Describe` call
//! each, over the Unix socket the policy gives or over TCP with mutual TLS. A plugin that cannot be
//! reached is registered as one that says why, so the registry refuses that
//! plugin alone and the node still starts.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use oss_ext::manifest::{Manifest, ManifestError};
use oss_ext::native::NativeInstance;
use oss_ext::{CallError, DescriptorError, FailureKind, Status, Tier};
use oss_ext_grpc::wire::RESPONSE_OVERHEAD;
use oss_ext_grpc::{GrpcClient, GrpcPlugin, MAX_PEM_BYTES, Tls};
use oss_mem::{MemoryBudget, Pool, Reservation};

use super::policy::{GrpcKeys, Policy, PolicyTier, TlsPaths};

/// The deadline of a call when the policy states none.
const DEFAULT_DEADLINE: Duration = Duration::from_secs(5);

/// The buffers one gRPC connection holds for the plugin's life: one 64 KiB
/// flow-control window and a pair of 16 KiB frames.
pub const GRPC_CONNECTION_BYTES: usize = 64 * 1024 + 2 * 16 * 1024;

/// A loaded gRPC plugin whose memory is reserved from the `Extensions` pool:
/// its connection's buffers for its life, and each call's body and response
/// ceiling while the call runs.
struct Reserved {
    plugin: GrpcPlugin,
    budget: MemoryBudget,
    _connection: Reservation,
}

impl NativeInstance for Reserved {
    fn manifest(&self) -> Vec<u8> {
        self.plugin.manifest()
    }

    fn tier(&self) -> Tier {
        Tier::Grpc
    }

    fn call(&self, point: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, CallError> {
        let bytes = input
            .len()
            .saturating_add(max_out)
            .saturating_add(RESPONSE_OVERHEAD);
        let Ok(_held) = self.budget.try_reserve(Pool::Extensions, bytes) else {
            return Err(CallError::busy());
        };
        self.plugin.call(point, input, max_out)
    }
}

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
        FailureKind::Unavailable => "could not be reached where the policy says it listens",
        FailureKind::Timeout => "did not answer Describe by its deadline",
        _ => "answered Describe with something that is not a manifest",
    }
}

/// Loads every gRPC plugin `policy` names, reserving from `budget`'s
/// `Extensions` pool, and answers the plugins to register under each entry's
/// name. With that pool at 0 none loads.
pub fn load_grpc(
    policy: &Policy,
    budget: &MemoryBudget,
) -> HashMap<String, Arc<dyn NativeInstance>> {
    let mut out: HashMap<String, Arc<dyn NativeInstance>> = HashMap::new();
    for entry in policy.entries() {
        if entry.tier != PolicyTier::Grpc {
            continue;
        }
        let instance: Arc<dyn NativeInstance> = match load(&entry.grpc, budget) {
            Ok(plugin) => Arc::new(plugin),
            Err(reason) => Arc::new(Unloaded(reason)),
        };
        out.insert(entry.name.clone(), instance);
    }
    out
}

/// The plugin an entry names, its connection's buffers reserved, or why it
/// cannot be loaded.
fn load(keys: &GrpcKeys, budget: &MemoryBudget) -> Result<Reserved, &'static str> {
    if budget.limit(Pool::Extensions) == 0 {
        return Err("the Extensions pool is 0, so no grpc plugin loads (OSS_EXTENSIONS_PERCENT)");
    }
    let connection = budget
        .try_reserve(Pool::Extensions, GRPC_CONNECTION_BYTES)
        .map_err(|_| "the Extensions pool cannot hold the buffers of its connection")?;
    let plugin = GrpcPlugin::load(client(keys)?).map_err(|e| why(&e))?;
    Ok(Reserved {
        plugin,
        budget: budget.clone(),
        _connection: connection,
    })
}

/// The client an entry names, or why it names none that can be used.
fn client(keys: &GrpcKeys) -> Result<GrpcClient, &'static str> {
    let deadline = keys
        .deadline_ms
        .map_or(DEFAULT_DEADLINE, Duration::from_millis);
    match (&keys.socket, keys.endpoint, &keys.tls) {
        (Some(socket), _, _) => Ok(GrpcClient::new(socket, deadline)),
        (None, Some(addr), Some(paths)) => Ok(GrpcClient::tcp(addr, tls(paths)?, deadline)),
        _ => Err("names no socket and no endpoint"),
    }
}

/// The mutual TLS settings whose PEM files `paths` names.
fn tls(paths: &TlsPaths) -> Result<Tls, &'static str> {
    let (ca, cert, key) = (pem(&paths.ca)?, pem(&paths.cert)?, pem(&paths.key)?);
    Tls::from_pem(&ca, &cert, &key, &paths.server_name).map_err(|e| e.0)
}

/// A PEM file, read in chunks and refused past [`MAX_PEM_BYTES`].
fn pem(path: &str) -> Result<Vec<u8>, &'static str> {
    use std::io::Read;
    const UNREADABLE: &str = "names a tls file that cannot be read";
    let mut file = std::fs::File::open(path).map_err(|_| UNREADABLE)?;
    let mut buf = [0u8; 8192];
    let mut out = Vec::new(); // ALLOC: one PEM file, once at start, at most MAX_PEM_BYTES.
    loop {
        let n = file.read(&mut buf).map_err(|_| UNREADABLE)?;
        if n == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(n) > MAX_PEM_BYTES {
            return Err("names a tls file over 64 KiB");
        }
        out.extend_from_slice(buf.get(..n).unwrap_or_default());
    }
}
