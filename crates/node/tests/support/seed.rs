//! A booted test node's configuration with the moved settings it names as
//! variables written to the cluster register first: a node reads a moved
//! setting only from the register, and warns about and ignores the variable.

use oss_node::boot::NodeConfig;
use oss_node::boot::persisted;

/// The configuration [`persisted::node_config`] reads from `lookup`, after
/// the moved settings `lookup` gives are written to the cluster register.
pub fn node_config(lookup: impl Fn(&str) -> Option<String>) -> NodeConfig {
    let given: Vec<(&str, String)> = persisted::moved()
        .into_iter()
        .filter_map(|(var, setting)| lookup(var).map(|value| (setting.key, value)))
        .collect();
    if !given.is_empty() {
        let changes: Vec<(&str, Option<&str>)> = given
            .iter()
            .map(|(key, value)| (*key, Some(value.as_str())))
            .collect();
        let mut buf = vec![0u8; 6 * oss_format::MAX_CLUSTER_SETTINGS_BYTES];
        persisted::register(&lookup)
            .expect("the register opens")
            .update(&changes, &mut buf)
            .expect("the register takes the moved settings");
    }
    persisted::node_config(lookup).expect("valid").0
}
