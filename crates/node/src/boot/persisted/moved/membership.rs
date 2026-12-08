//! The membership knobs that moved: each environment variable and the setting that replaces it.

use oss_types::settings::Setting;

/// Each moved membership variable and its setting. The Kubernetes API
/// address, token file and CA file are not here: they stay in the environment.
pub(super) fn moved() -> Vec<(&'static str, &'static Setting)> {
    use crate::settings::membership as m;
    // ALLOC: one entry a moved knob, at start.
    vec![
        ("OSS_MEMBERSHIP_PROVIDER", m::PROVIDER.setting()),
        ("OSS_MEMBERSHIP_POLL_MS", m::POLL_MILLIS.setting()),
        ("OSS_MEMBERSHIP_K8S_SERVICE", m::K8S_SERVICE.setting()),
        ("OSS_MEMBERSHIP_K8S_NAMESPACE", m::K8S_NAMESPACE.setting()),
        ("OSS_MEMBERSHIP_K8S_PORT_NAME", m::K8S_PORT_NAME.setting()),
        (
            "OSS_MEMBERSHIP_K8S_POD_NAME_IS_NODE_ID",
            m::K8S_POD_NAME_IS_NODE_ID.setting(),
        ),
    ]
}
