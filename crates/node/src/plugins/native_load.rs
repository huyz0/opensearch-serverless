//! Loading the native libraries a policy names at start (docs/specs/plugin-system
//! slice 5): each file is read once, judged by the hash the policy states,
//! copied privately and loaded. A library that cannot be loaded is registered
//! as one that says why, so the registry refuses that plugin alone. The
//! crash-loop guard refuses a library that was active at two unclean exits in
//! a row under the same policy entry (AC-30).

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Once};

use oss_ext::host::Host;
use oss_ext::manifest::{Manifest, ManifestError};
use oss_ext::native::NativeInstance;
use oss_ext::{CallError, DescriptorError, Status};
use oss_ext_native::guard::CrashGuard;
use oss_ext_native::library::{LoadError, LoadedLibrary};
use oss_ext_native::private::{CopyError, PrivateCopy};
use oss_ext_native::trust::{
    TrustError, hash_hex, read_library, verified_hash, verified_signature,
};

use super::native_meter::{PoolMeter, working_set};
use super::policy::{Entry, Policy, PolicyTier};
use super::stuck::{NativeStuck, StuckAction, StuckPolicy};
use oss_mem::{MemoryBudget, Reservation};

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

/// A loaded library that marks itself active with the crash-loop guard
/// before its first call, so a crash from then on counts against it, and
/// reports each call it leaves stuck to the node's stuck policy.
struct Guarded {
    lib: LoadedLibrary,
    guard: CrashGuard,
    id: String,
    entry: String,
    marked: Once,
    stuck: Arc<StuckPolicy>,
    reported: AtomicUsize,
    allow_unmetered: bool,
    _memory: Option<Reservation>,
}

impl NativeInstance for Guarded {
    fn manifest(&self) -> Vec<u8> {
        self.lib.manifest()
    }

    fn call(&self, point: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, CallError> {
        self.call_host(point, input, max_out, &oss_ext::host::NoHost)
    }

    fn call_host(
        &self,
        point: &str,
        input: &[u8],
        max_out: usize,
        host: &dyn Host,
    ) -> Result<Vec<u8>, CallError> {
        // A library that said `allocator: host` and made no host allocation
        // in its first calls is flagged unmetered and refused from then on.
        if self.lib.unmetered() && !self.allow_unmetered {
            return Err(CallError::unavailable(UNMETERED));
        }
        self.marked
            .call_once(|| self.guard.mark(&self.id, &self.entry));
        let result = self.lib.call_host(point, input, max_out, host);
        let now = self.lib.stuck_calls();
        let before = self.reported.fetch_max(now, Ordering::SeqCst);
        for _ in before..now {
            self.stuck.stuck();
        }
        result
    }

    fn metering(&self) -> Option<oss_ext::native::Metering> {
        self.lib.metering()
    }
}

/// A loaded library the policy keeps: one that does not say `allocator:
/// host` is refused unless the entry names `allow_unmetered`, and its declared
/// `memory_bytes` is reserved from the pool for its life.
fn admitted(
    loaded: Result<LoadedLibrary, &'static str>,
    entry: &Entry,
    budget: Option<&MemoryBudget>,
) -> Result<(LoadedLibrary, Option<Reservation>), &'static str> {
    let lib = loaded?;
    if lib.unmetered() && !entry.allow_unmetered {
        return Err(UNMETERED);
    }
    let declared = lib
        .read_manifest()
        .ok()
        .and_then(|m| m.limits().memory_bytes);
    let memory = match budget {
        Some(b) => working_set(b, declared)?,
        None => None,
    };
    Ok((lib, memory))
}

/// Why an unmetered library is refused.
const UNMETERED: &str = "is unmetered: its manifest does not say allocator host, or it made no host allocation in its first 8 calls, and the policy does not name allow_unmetered";

/// What the guard knows a policy entry by: a hash of what decides which code
/// runs and how, so a changed entry clears a refusal.
fn entry_key(entry: &Entry) -> String {
    let text = format!(
        "{}\0{:?}\0{:?}\0{:?}\0{:?}\0{:?}",
        entry.id,
        entry.library,
        entry.sha256,
        entry.signer,
        entry.signature,
        entry.grpc.deadline_ms
    ); // ALLOC: start-time, one entry.
    hash_hex(text.as_bytes())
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

fn load(
    path: &str,
    trust: &Trust,
    id: &str,
    dir: &Path,
    budget: Option<&MemoryBudget>,
) -> Result<LoadedLibrary, &'static str> {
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
    let meter = budget
        .and_then(PoolMeter::new)
        .map(|m| Arc::new(m) as Arc<dyn oss_ext_native::hostfns::Meter>);
    LoadedLibrary::load_metered(&copy, id, meter).map_err(|e| why(&e))
}

/// Loads every native library `policy` names into `dir`, and answers the
/// plugins to register under each entry's name; the crash-loop guard keeps
/// its files in `dir/state`, and a stuck call is counted, never acted on.
pub fn load_libraries(policy: &Policy, dir: &Path) -> HashMap<String, Arc<dyn NativeInstance>> {
    let count_only = NativeStuck {
        action: StuckAction::Quarantine,
        max_stuck: u32::MAX,
    };
    let stuck = Arc::new(StuckPolicy::new(count_only, || {}));
    let host = NativeHost {
        guard: &CrashGuard::new(dir.join("state")),
        stuck: &stuck,
        budget: None,
    };
    load_guarded(policy, dir, &host)
}

/// What the node gives the native libraries it loads.
pub struct NativeHost<'a> {
    /// The crash-loop guard's files.
    pub guard: &'a CrashGuard,
    /// Where each stuck call is reported.
    pub stuck: &'a Arc<StuckPolicy>,
    /// The budget whose `Extensions` pool a library's host allocations and
    /// declared `memory_bytes` are charged to; none charges nothing.
    pub budget: Option<&'a MemoryBudget>,
}

/// [`load_libraries`] with what `host` gives: the guard's files, the stuck
/// policy and the memory pool.
pub fn load_guarded(
    policy: &Policy,
    dir: &Path,
    host: &NativeHost<'_>,
) -> HashMap<String, Arc<dyn NativeInstance>> {
    let (guard, stuck) = (host.guard, host.stuck);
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
        let key = entry_key(entry);
        let instance: Arc<dyn NativeInstance> = if !guard.admit(&entry.id, &key) {
            Arc::new(Unloaded("crashed twice"))
        } else {
            // Marked while the constructors and init run: a library that
            // crashes the process there counts against itself.
            let loaded = guard.while_loading(&entry.id, &key, || {
                admitted(
                    load(path, &trust, &entry.id, dir, host.budget),
                    entry,
                    host.budget,
                )
            });
            match loaded {
                Ok((lib, memory)) => Arc::new(Guarded {
                    lib: lib.with_deadline(deadline),
                    guard: guard.clone(),
                    id: entry.id.clone(),
                    entry: key,
                    marked: Once::new(),
                    stuck: Arc::clone(stuck),
                    reported: AtomicUsize::new(0),
                    allow_unmetered: entry.allow_unmetered,
                    _memory: memory,
                }),
                Err(reason) => Arc::new(Unloaded(reason)),
            }
        };
        out.insert(entry.name.clone(), instance);
    }
    out
}
