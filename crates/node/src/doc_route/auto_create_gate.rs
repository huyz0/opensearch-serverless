//! The security gate for auto-create: a caller with an identity makes a
//! missing index by writing to it only when its roles grant
//! `indices:admin/auto_create` on that name, and never a system index it may
//! not name. A configuration that cannot be read refuses.

use std::sync::Arc;

use oss_rest::{Exception, Identity};

use super::auto_create::Gate;
use crate::security_authz::SystemGuard;
use crate::security_state::SecurityState;
use crate::security_who::who;

/// The action stock checks before it makes an index for a write.
const ACTION: &str = "indices:admin/auto_create";

/// The gate over the node's security state.
pub struct SecurityGate {
    state: Arc<SecurityState>,
    system: SystemGuard,
}

impl SecurityGate {
    /// A gate judging by `state`, refusing the system indices `system` names.
    pub fn new(state: Arc<SecurityState>, system: SystemGuard) -> Self {
        Self { state, system }
    }
}

impl Gate for SecurityGate {
    fn allows(&self, identity: &Identity, index: &str) -> Result<(), (u16, Exception)> {
        let Ok(config) = self.state.config() else {
            return Err((
                503,
                Exception::new(
                    "security_exception",
                    "The security configuration is unavailable",
                ),
            ));
        };
        let user = who(identity);
        if !self.system.refuses(&config, user, &[index])
            && config.indices_allow(user, ACTION, &[index])
        {
            return Ok(());
        }
        Err((
            403,
            Exception::new(
                "security_exception",
                // ALLOC: one refusal, once.
                format!("no permissions for [{ACTION}] on [{index}]"),
            ),
        ))
    }
}

/// Binds the gate of a node with security on to its auto-create setting.
pub(crate) fn bind(live: &crate::plugin_gates::PluginGates, state: &Arc<SecurityState>) {
    let system = SystemGuard::live(Arc::clone(&live.system_indices));
    live.auto_create
        .bind_gate(Arc::new(SecurityGate::new(Arc::clone(state), system)));
}
