//! Loading the native libraries a policy names at start (docs/specs/plugin-system
//! slice 5): each file is read once, judged by the hash the policy states,
//! copied privately and loaded. A library that cannot be loaded is registered
//! as one that says why, so the registry refuses that plugin alone.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use oss_ext::manifest::{Manifest, ManifestError};
use oss_ext::native::NativeInstance;
use oss_ext::{CallError, DescriptorError, Status};
use oss_ext_native::library::{LoadError, LoadedLibrary};
use oss_ext_native::private::{CopyError, PrivateCopy};
use oss_ext_native::trust::{TrustError, read_library, verified_hash, verified_signature};

use super::policy::{Policy, PolicyTier};

/// A library that could not be loaded: it holds the reason the registry shows.
struct Unloaded(&'static str);

impl NativeInstance for Unloaded {
    fn manifest(&self) -> Vec<u8> {
        Vec::new()
    }

    fn read_manifest(&self) -> Result<Manifest, ManifestError> {
        Err(DescriptorError::new("library", self.0).into())
    }

    fn call(&self, _: &str, _: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
        Err(CallError::from_status(Status::Unsupported, b""))
    }
}

fn why(e: &LoadError) -> &'static str {
    match e {
        LoadError::Copy(_) => "the private copy is not what was verified",
        LoadError::Open(_) => "the system could not load it",
        LoadError::Missing(_) => "does not export the plugin ABI",
        LoadError::Abi(_) => "was built for a plugin API this node does not accept",
        LoadError::Failed(_, _) => "its start-up answered a failure",
        LoadError::Manifest(_) => "its manifest was refused or is not the policy's plugin",
    }
}

/// What the policy trusts a library by.
enum Trust<'a> {
    /// Its SHA-256.
    Hash(&'a str),
    /// A signature of its id and hash by this public key.
    Signed { signer: &'a str, signature: &'a str },
}

fn load(path: &str, trust: &Trust, id: &str, dir: &Path) -> Result<LoadedLibrary, &'static str> {
    let bytes = read_library(Path::new(path)).map_err(|_| "could not be read")?;
    let judged = match trust {
        Trust::Hash(hash) => verified_hash(&bytes, std::slice::from_ref(&(*hash).to_owned())),
        Trust::Signed { signer, signature } => verified_signature(&bytes, id, signer, signature),
    };
    let hash = judged.map_err(|e| match e {
        TrustError::TooLarge => "is larger than a library may be",
        TrustError::NotAllowed(_) => "does not hash to the policy's sha256",
        TrustError::BadSignature => "is not signed by the policy's key for this plugin",
    })?;
    let copy = PrivateCopy::write(dir, &hash, &bytes).map_err(|e| match e {
        CopyError::Open(_) => "the plugin directory is open to other users",
        CopyError::Changed(_) => "the private copy is not what was verified",
        CopyError::Io(_) => "could not be copied privately",
    })?;
    LoadedLibrary::load(&copy, id).map_err(|e| why(&e))
}

/// Loads every native library `policy` names into `dir`, and answers the
/// plugins to register under each entry's name.
pub fn load_libraries(policy: &Policy, dir: &Path) -> HashMap<String, Arc<dyn NativeInstance>> {
    let mut out: HashMap<String, Arc<dyn NativeInstance>> = HashMap::new();
    for entry in policy.entries() {
        let (PolicyTier::Native, Some(path)) = (entry.tier, entry.library.as_deref()) else {
            continue;
        };
        let trust = match (
            entry.sha256.as_deref(),
            entry.signer.as_deref(),
            entry.signature.as_deref(),
        ) {
            (Some(hash), _, _) => Trust::Hash(hash),
            (None, Some(signer), Some(signature)) => Trust::Signed { signer, signature },
            _ => continue,
        };
        let deadline = entry.grpc.deadline_ms.map_or(
            oss_ext_native::library::DEFAULT_DEADLINE,
            std::time::Duration::from_millis,
        );
        let instance: Arc<dyn NativeInstance> = match load(path, &trust, &entry.id, dir) {
            Ok(lib) => Arc::new(lib.with_deadline(deadline)),
            Err(reason) => Arc::new(Unloaded(reason)),
        };
        out.insert(entry.name.clone(), instance);
    }
    out
}
