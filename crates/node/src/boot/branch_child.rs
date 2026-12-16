//! A branch child serves with its own security, inherited from its source
//! at the fork (ADR 0216); a source never waits on its branches.
use super::branch::Mount;

/// Refuses to serve a source whose access register still records gateway
/// registrations or an unfinished policy fence from a build that ran branch
/// gateways: such a child expects this source to wait for it before every
/// policy change, which this build no longer does. Retire those children
/// first; `oss-node branch status` lists them. Costs one register read at
/// start, on a source only.
///
/// # Errors
/// A gateway-era registration or fence, or an unreadable access register.
pub(super) fn refuse_gateway_era(mount: &Mount) -> Result<(), super::BootError> {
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
