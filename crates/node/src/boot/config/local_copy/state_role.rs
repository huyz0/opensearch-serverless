//! The state role's node configuration: `serverless.state.*`, read as
//! node settings when the node starts.

use std::collections::HashMap;
use std::path::PathBuf;

use oss_state::NodeId;
use oss_types::settings::Setting;

use crate::state_role::settings::{self, Resolved};

/// What a node running a state replica starts with.
#[derive(Clone, Debug)]
pub struct StateConfig {
    /// Timing, snapshot policy and queue sizes.
    pub resolved: Resolved,
    /// The replica's directory.
    pub dir: PathBuf,
    /// The group's voters, `(voter id, node id)`.
    pub voters: Vec<(NodeId, String)>,
    /// This node's voter id.
    pub me: NodeId,
}

impl PartialEq for StateConfig {
    fn eq(&self, other: &Self) -> bool {
        (&self.dir, &self.voters, self.me) == (&other.dir, &other.voters, other.me)
    }
}
impl Eq for StateConfig {}

/// The configuration, or `None` when the role is off.
///
/// # Errors
/// A value is refused, or the role is on and this node is not a voter, has
/// no voter list, or has no directory to keep a log in.
pub(in crate::boot) fn read(
    or: &dyn Fn(&str, &str) -> String,
    node_id: &str,
) -> Result<Option<StateConfig>, String> {
    let mut values: HashMap<String, String> = HashMap::new();
    for setting in settings::SETTINGS {
        let Setting { key, .. } = setting;
        let value = or(key, "");
        if !value.is_empty() {
            values.insert((*key).to_owned(), value);
        }
    }
    if or(settings::ENABLED.setting().key, "false") != "true" {
        // A node that does not run the role is not held to its settings.
        return Ok(None);
    }
    let resolved = settings::read(&values).map_err(|e| format!("{}: {}", e.key, e.message))?;
    if !resolved.enabled {
        return Ok(None);
    }
    let voters = settings::parse_voters(&or(settings::VOTERS.setting().key, ""))
        .map_err(|e| format!("{}: {e}", settings::VOTERS.setting().key))?;
    let me = voters
        .iter()
        .find(|(_, n)| n == node_id)
        .map(|(id, _)| *id)
        .ok_or_else(|| format!("node [{node_id}] is not in serverless.state.voters"))?;
    let dir = match or(settings::DIR.setting().key, "").as_str() {
        "" => match or("OSS_LOCAL_COPY_DIR", "").as_str() {
            "" => {
                return Err(
                    "serverless.state.enabled needs serverless.state.dir or OSS_LOCAL_COPY_DIR"
                        .to_owned(),
                );
            }
            copies => PathBuf::from(copies).join("state"),
        },
        dir => PathBuf::from(dir),
    };
    Ok(Some(StateConfig {
        resolved,
        dir,
        voters,
        me,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_with(vars: &[(&str, &str)], node: &str) -> Result<Option<StateConfig>, String> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let or = |key: &str, default: &str| vars.get(key).cloned().unwrap_or(default.to_owned());
        read(&or, node)
    }

    const ON: [(&str, &str); 3] = [
        ("serverless.state.enabled", "true"),
        ("serverless.state.voters", "1=a,2=b,3=c"),
        ("serverless.state.dir", "/tmp/s"),
    ];

    #[test]
    fn off_by_default_and_on_names_this_nodes_voter() {
        assert!(read_with(&[], "a").unwrap().is_none());
        let c = read_with(&ON, "b").unwrap().unwrap();
        assert_eq!((c.me, c.voters.len()), (2, 3));
        assert_eq!(c.dir, PathBuf::from("/tmp/s"));
    }

    #[test]
    fn a_non_voter_or_a_missing_directory_is_refused() {
        assert!(read_with(&ON, "z").is_err());
        let no_dir = &ON[..2];
        assert!(read_with(no_dir, "a").is_err());
        let mut with_copies = no_dir.to_vec();
        with_copies.push(("OSS_LOCAL_COPY_DIR", "/c"));
        assert_eq!(
            read_with(&with_copies, "a").unwrap().unwrap().dir,
            PathBuf::from("/c/state")
        );
    }
}
