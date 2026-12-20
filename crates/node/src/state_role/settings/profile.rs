//! `serverless.state.profile`: one switch that puts a cluster's metadata,
//! leases and shard registers on the state group, so an EBS-only cluster
//! is one line of configuration and no other cluster moves by accident.

use oss_types::settings::{Scope, StrSetting};

/// `serverless.state.profile`: what the four register backends default to.
pub const PROFILE: StrSetting = StrSetting::new(
    "serverless.state.profile",
    "",
    Scope::Node,
    "Empty, or `ebs`: every register backend (`serverless.state.backend`, \
     `serverless.state.metadata.backend`, `serverless.state.membership.backend` and \
     `serverless.state.shards.backend`) then defaults to `group`, which makes the whole cluster \
     EBS-only: every index is `ebs`, hybrid indices and restores are refused, copy confirmations \
     and the quorum write log default to on and are stored at the first start, and the voters \
     must give their addresses (`id=node_id@host:port`). A backend set explicitly still wins. Set it the \
     same on every node; the cluster records the backends of the first node to start.",
);

/// The value each register backend takes when it is not set.
///
/// # Errors
/// The profile is neither empty nor `ebs`.
pub fn backend_default(profile: &str) -> Result<&'static str, String> {
    match profile {
        "" => Ok("blob"),
        "ebs" => Ok("group"),
        other => Err(format!("{}: [{other}] is not empty or ebs", PROFILE.key())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_ebs_profile_defaults_the_backends_to_the_group() {
        assert_eq!(backend_default(""), Ok("blob"));
        assert_eq!(backend_default("ebs"), Ok("group"));
        assert!(backend_default("hybrid").is_err());
    }
}
