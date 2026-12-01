//! The native form of a plugin and the guarded way every call to it is made
//! (docs/specs/plugin-system AC-7, AC-10, AC-11).
//!
//! A [`NativeInstance`] is code in this process, linked in or loaded from a
//! library behind the same trait. The [`Guard`] puts the bulkhead, the circuit
//! breaker and `catch_unwind` around every call, and holds no lock while the
//! plugin runs.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;

use crate::breaker::{Breaker, BreakerConfig, BreakerState, Decision, Outcome};
use crate::catalogue::Tier;
use crate::error::{CallError, FailureKind};
use crate::host::{Host, NoHost};
use crate::manifest::{Manifest, ManifestError};
pub use crate::tenant_breakers::MAX_TENANTS;
use crate::tenant_breakers::TenantBreakers;

/// The most calls to one plugin at once.
pub const MAX_CONCURRENT: usize = 8;
/// The most calls for one tenant at once.
pub const MAX_PER_TENANT: usize = 2;

/// How a loaded library's heap is metered, as the status route shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Metering {
    /// Allocations the library made through the host's `alloc`.
    pub host_allocs: u64,
    /// Bytes it holds through the host's allocator now.
    pub held_bytes: u64,
    /// Its heap is not seen: its manifest does not say `allocator: host`, or
    /// it says so and made no host allocation in its first calls.
    pub unmetered: bool,
}

/// A plugin that runs in this process.
pub trait NativeInstance: Send + Sync {
    /// The manifest this plugin declares, as the parser reads it.
    fn manifest(&self) -> Vec<u8>;

    /// The tier this plugin runs on. A plugin in this process, native or
    /// linked in, leaves this as it is; a WASM module's adapter says `Wasm`.
    fn tier(&self) -> Tier {
        Tier::Native
    }

    /// The manifest as this tier delivers it. A native plugin's is the bytes
    /// of [`NativeInstance::manifest`]; a WASM module's is its descriptor.
    ///
    /// # Errors
    ///
    /// [`ManifestError`] as [`Manifest::parse`].
    fn read_manifest(&self) -> Result<Manifest, ManifestError> {
        Manifest::parse(&self.manifest())
    }

    /// Serves one call of `point` with `input`, answering at most `max_out`
    /// bytes.
    ///
    /// # Errors
    ///
    /// The failure, typed as a module's status is.
    fn call(&self, point: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, CallError>;

    /// [`NativeInstance::call`] with `host` to ask for what the plugin was
    /// granted. A plugin that asks for nothing leaves this as it is.
    ///
    /// # Errors
    ///
    /// The failure, typed as a module's status is.
    fn call_host(
        &self,
        point: &str,
        input: &[u8],
        max_out: usize,
        _host: &dyn Host,
    ) -> Result<Vec<u8>, CallError> {
        self.call(point, input, max_out)
    }

    /// How this plugin's heap is metered; none for one that is not a loaded
    /// library (linked in, WASM, gRPC), whose memory the node bounds itself.
    fn metering(&self) -> Option<Metering> {
        None
    }
}

/// Why a guarded call did not return the plugin's bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardError {
    /// Eight calls to the plugin are already running.
    PluginBusy,
    /// Two calls for the tenant are already running.
    TenantBusy,
    /// The breaker is open.
    BreakerOpen,
    /// The plugin panicked.
    Panicked,
    /// The plugin answered with a failure, or an output over its ceiling.
    Failed(CallError),
}

impl GuardError {
    /// The HTTP status the failure answers.
    pub fn http_status(&self) -> u16 {
        match self {
            Self::PluginBusy | Self::TenantBusy => 429,
            Self::BreakerOpen => 503,
            Self::Panicked => 500,
            Self::Failed(e) => e.http_status(),
        }
    }

    /// The error type the failure answers with.
    pub fn code(&self) -> &'static str {
        match self {
            Self::PluginBusy | Self::TenantBusy => "plugin_busy",
            Self::BreakerOpen => "plugin_unavailable",
            Self::Panicked => "plugin_failed",
            Self::Failed(e) => match e.kind() {
                FailureKind::Malformed | FailureKind::NotInitialized | FailureKind::Unsupported => {
                    "plugin_malformed"
                }
                FailureKind::Busy => "plugin_busy",
                FailureKind::Timeout => "plugin_timeout",
                FailureKind::Unavailable => "plugin_unavailable",
                FailureKind::ModuleFailed | FailureKind::Trap | FailureKind::Limit => {
                    "plugin_failed"
                }
                _ => "plugin_rejected",
            },
        }
    }
}

struct Gate {
    /// The plugin's own failures: a timeout, an unreachable plugin.
    breaker: Breaker,
    /// The failures a caller's input can cause, one breaker for each tenant.
    tenant_breakers: TenantBreakers,
    running: usize,
    tenants: HashMap<String, usize>,
}

/// The bulkhead, breaker and panic fence for one plugin.
pub struct Guard {
    gate: Mutex<Gate>,
}

/// Frees a bulkhead place when the call ends, however it ends.
struct Place<'a> {
    guard: &'a Guard,
    tenant: &'a str,
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        let mut g = self.guard.lock();
        g.running = g.running.saturating_sub(1);
        if self.tenant.is_empty() {
            return;
        }
        if let Some(n) = g.tenants.get_mut(self.tenant) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                g.tenants.remove(self.tenant);
            }
        }
    }
}

/// Which breaker a failure counts toward.
enum Counted {
    /// The plugin's: it timed out, could not be reached or was cancelled.
    Plugin,
    /// The calling tenant's: a caller's input can cause it (a trap, a limit,
    /// a malformed or oversized answer, a panic).
    Input,
    /// Neither: the caller's own error, or capacity.
    Neither,
}

fn outcome_of(error: &GuardError) -> Counted {
    match error {
        GuardError::Panicked => Counted::Input,
        GuardError::Failed(e) => match e.kind() {
            FailureKind::ModuleFailed
            | FailureKind::Trap
            | FailureKind::Limit
            | FailureKind::Malformed
            | FailureKind::NotInitialized
            | FailureKind::OutputTooLarge => Counted::Input,
            FailureKind::Timeout | FailureKind::Unavailable | FailureKind::Cancelled => {
                Counted::Plugin
            }
            _ => Counted::Neither,
        },
        _ => Counted::Neither,
    }
}

impl Guard {
    /// A guard whose breaker has `config` and jitters from `seed`.
    pub fn new(config: BreakerConfig, seed: u64) -> Self {
        Self {
            gate: Mutex::new(Gate {
                breaker: Breaker::new(config, seed),
                tenant_breakers: TenantBreakers::new(config, seed),
                running: 0,
                // ALLOC: at most MAX_CONCURRENT entries, each removed at zero.
                tenants: HashMap::new(),
            }),
        }
    }

    /// The lock, recovered if a panic poisoned it: the state it guards is
    /// plain counters, valid after any panic.
    fn lock(&self) -> std::sync::MutexGuard<'_, Gate> {
        self.gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Where the plugin's breaker is: the one its own failures open.
    pub fn state(&self) -> BreakerState {
        self.lock().breaker.state()
    }

    /// Where `tenant`'s breaker is: the one that tenant's input failures open.
    pub fn tenant_state(&self, tenant: &str) -> BreakerState {
        self.lock().tenant_breakers.state(tenant)
    }

    /// How many tenants' breakers are remembered, at most [`MAX_TENANTS`].
    pub fn tenant_breakers(&self) -> usize {
        self.lock().tenant_breakers.len()
    }

    /// How many tenants have a call running now.
    pub fn tenants_in_flight(&self) -> usize {
        self.lock().tenants.len()
    }

    /// Calls `plugin` for `tenant` at `now_ms`. No lock is held while the
    /// plugin runs; a panic is caught and counted as a failure.
    ///
    /// # Errors
    ///
    /// Why the call was refused or failed.
    pub fn call(
        &self,
        plugin: &dyn NativeInstance,
        tenant: &str,
        point: &str,
        input: &[u8],
        max_out: usize,
        now_ms: impl Fn() -> u64,
    ) -> Result<Vec<u8>, GuardError> {
        self.call_host(plugin, tenant, point, input, max_out, &NoHost, now_ms)
    }

    /// [`Guard::call`] giving the plugin `host` to ask for what it was
    /// granted.
    ///
    /// # Errors
    ///
    /// Why the call was refused or failed.
    #[allow(clippy::too_many_arguments)]
    pub fn call_host(
        &self,
        plugin: &dyn NativeInstance,
        tenant: &str,
        point: &str,
        input: &[u8],
        max_out: usize,
        host: &dyn Host,
        now_ms: impl Fn() -> u64,
    ) -> Result<Vec<u8>, GuardError> {
        let (decision, mine) = {
            let mut g = self.lock();
            if g.running >= MAX_CONCURRENT {
                return Err(GuardError::PluginBusy);
            }
            // A call with no tenant is held to the plugin's limit only.
            if !tenant.is_empty() && g.tenants.get(tenant).copied().unwrap_or(0) >= MAX_PER_TENANT {
                return Err(GuardError::TenantBusy);
            }
            // A call with no tenant answers to the plugin's breaker for
            // every failure.
            let mine = if tenant.is_empty() {
                Decision::Call
            } else {
                g.tenant_breakers.allow(tenant, now_ms())
            };
            if mine == Decision::Reject {
                return Err(GuardError::BreakerOpen);
            }
            let decision = g.breaker.allow(now_ms());
            if decision == Decision::Reject {
                // The tenant's probe, if it was one, was not made.
                g.tenant_breakers
                    .record(tenant, mine, Outcome::Neutral, now_ms());
                return Err(GuardError::BreakerOpen);
            }
            g.running = g.running.saturating_add(1);
            if !tenant.is_empty() {
                // ALLOC: one entry for a tenant with a call running.
                let n = g.tenants.entry(tenant.to_owned()).or_insert(0);
                *n = n.saturating_add(1);
            }
            (decision, mine)
        };
        let _place = Place {
            guard: self,
            tenant,
        };
        let result = match catch_unwind(AssertUnwindSafe(|| {
            plugin.call_host(point, input, max_out, host)
        })) {
            Err(_) => Err(GuardError::Panicked),
            Ok(Err(e)) => Err(GuardError::Failed(e)),
            Ok(Ok(out)) if out.len() > max_out => Err(GuardError::Failed(
                CallError::malformed_because("output over its ceiling"),
            )),
            Ok(Ok(out)) => Ok(out),
        };
        let (plugin, input) = match &result {
            Ok(_) => (Outcome::Success, Outcome::Success),
            Err(e) => match outcome_of(e) {
                Counted::Plugin => (Outcome::Failure, Outcome::Neutral),
                // With no tenant, the caller's input failures count against the plugin.
                Counted::Input if tenant.is_empty() => (Outcome::Failure, Outcome::Neutral),
                Counted::Input => (Outcome::Neutral, Outcome::Failure),
                Counted::Neither => (Outcome::Neutral, Outcome::Neutral),
            },
        };
        let mut g = self.lock();
        g.breaker.record(decision, plugin, now_ms());
        if !tenant.is_empty() {
            g.tenant_breakers.record(tenant, mine, input, now_ms());
        }
        drop(g);
        result
    }
}
