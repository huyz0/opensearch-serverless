//! The membership knobs that moved: each environment variable and the setting that replaces it.

use oss_types::settings::{Kind, Setting, Source};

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

/// A DNS label as Kubernetes names a service or a namespace: lower-case
/// letters, digits and `-`, at most 63, neither first nor last a `-`.
fn dns_label(text: &str) -> bool {
    let bytes = text.as_bytes();
    let edge = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    !bytes.is_empty()
        && bytes.len() <= 63
        && bytes.first().copied().is_some_and(edge)
        && bytes.last().copied().is_some_and(edge)
        && bytes.iter().all(|b| edge(*b) || *b == b'-')
}

/// A plugin id as the plugin system spells one: `[a-z][a-z0-9_-]{1,40}`.
fn plugin_id(id: &str) -> bool {
    let mut chars = id.chars();
    (2..=41).contains(&id.len())
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Whether the held membership settings name a provider the node can run.
fn provider_ok(held: &dyn Source) -> bool {
    use crate::settings::membership as m;
    let provider = held.value(m::PROVIDER.setting().key).unwrap_or("s3-lease");
    match provider {
        "s3-lease" | oss_cluster::provider::SEEDS => true,
        "kubernetes" => held
            .value(m::K8S_SERVICE.setting().key)
            .is_some_and(dns_label),
        other => other.strip_prefix("plugin:").is_some_and(plugin_id),
    }
}

/// The value the reader sees for the moved variable `var`, given what the
/// register holds: a value that would refuse the node's start is answered by
/// the default instead, so a bad write to the register cannot crash-loop a
/// node (ADR 0191). `value` is the setting's own answer.
pub(in crate::boot) fn vetted(var: &str, value: String, held: &dyn Source) -> String {
    use crate::settings::membership as m;
    let fallback = |s: &Setting| match s.kind {
        Kind::Str { default } => default.to_owned(),
        _ => value.clone(),
    };
    match var {
        "OSS_MEMBERSHIP_PROVIDER" if !provider_ok(held) => fallback(m::PROVIDER.setting()),
        "OSS_MEMBERSHIP_K8S_SERVICE" if !value.is_empty() && !dns_label(&value) => {
            fallback(m::K8S_SERVICE.setting())
        }
        "OSS_MEMBERSHIP_K8S_NAMESPACE" if !value.is_empty() && !dns_label(&value) => {
            fallback(m::K8S_NAMESPACE.setting())
        }
        _ => value,
    }
}

/// A line for each held membership value `vetted` refuses.
pub(in crate::boot) fn warnings(held: &dyn Source) -> Vec<String> {
    use crate::settings::membership as m;
    // ALLOC: at most three lines, at start.
    let mut out = Vec::new();
    if !provider_ok(held) {
        out.push(format!(
            "the cluster setting [{}] names no provider this node can run (kubernetes needs a valid {}); the node uses s3-lease",
            m::PROVIDER.setting().key,
            m::K8S_SERVICE.setting().key
        ));
    }
    for s in [m::K8S_SERVICE.setting(), m::K8S_NAMESPACE.setting()] {
        if held
            .value(s.key)
            .is_some_and(|v| !v.is_empty() && !dns_label(v))
        {
            out.push(format!(
                "the cluster setting [{}] is not a DNS label and is ignored",
                s.key
            ));
        }
    }
    out
}
