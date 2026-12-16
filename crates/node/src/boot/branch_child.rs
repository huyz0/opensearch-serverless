//! A branch child serves with its own security, inherited from its source
//! at the fork (ADR 0216); a source never waits on its branches.
use super::branch::Mount;

/// Refuses, before anything is mounted, a live branch child without
/// security unless it is a local test (a filesystem store on a loopback
/// address): it serves the source's data as of the fork, so an open one
/// would serve it to anyone.
///
/// # Errors
/// An unsecured live branch child outside a local test.
pub(super) fn refuse_open(config: &super::NodeConfig) -> Result<(), super::BootError> {
    if config.branch.is_some()
        && config.branch_catalog.is_some()
        && !config.security
        && (!matches!(config.store, super::StoreChoice::Fs { .. })
            || !config.http.ip().is_loopback())
    {
        return Err(super::BootError::Config(
            "managed branches require security".into(),
        ));
    }
    Ok(())
}

/// Checks a mount before assembly and names the deployment a branch child
/// serves, so tokens issued elsewhere admit no one on it (ADR 0216).
///
/// # Errors
/// A gateway-era source.
pub(super) fn prepare(
    assembly: &mut crate::assemble::Config,
    mount: &Mount,
    config: &super::NodeConfig,
) -> Result<(), super::BootError> {
    if mount.child.is_some() {
        let source = config.branch_catalog.as_deref().unwrap_or_default();
        let name = config.branch.as_deref().unwrap_or_default();
        // ALLOC: one deployment id, once a node.
        assembly.deployment = Some([source, name].concat().into());
    }
    refuse_gateway_era(mount)
}

/// Refuses to serve a source whose access register still records gateway
/// registrations or an unfinished policy fence from a build that ran branch
/// gateways: such a child expects this source to wait for it before every
/// policy change, which this build no longer does. Retire those children
/// first with the previous build; its `oss-node branch access-status`
/// lists them. Costs one register read at
/// start, on a source only.
///
/// # Errors
/// A gateway-era registration or fence, or an unreadable access register.
fn refuse_gateway_era(mount: &Mount) -> Result<(), super::BootError> {
    let Some(source) = mount.collector.as_ref() else {
        return Ok(());
    };
    let status = match source.access().status() {
        Ok(status) => status,
        Err(oss_blob::BlobError::NotFound) => return Ok(()),
        Err(e) => {
            return Err(super::BootError::Config(format!(
                "branch access register: {e}"
            )));
        }
    };
    if status.registrations != 0 || status.phase != "open" {
        return Err(super::BootError::Config(format!(
            "this source has {} branch gateway registrations in phase {}: retire its gateway-era branches with the previous build first (ADR 0216)",
            status.registrations, status.phase
        )));
    }
    Ok(())
}

/// Stops a mounted child from serving once its branch is retired.
pub(super) fn install(router: &mut oss_rest::Router, mount: &Mount) {
    if let Some(child) = mount.child.as_ref().filter(|v| v.managed()) {
        let child = child.clone();
        // ALLOC: one callback per mounted branch router.
        router.set_serving_check(std::sync::Arc::new(move || child.serving()));
    }
}
