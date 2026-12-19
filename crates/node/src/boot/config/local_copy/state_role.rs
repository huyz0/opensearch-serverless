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
    /// The group's voters, `(voter id, node id)`; for a joiner, the
    /// members it was pointed at.
    pub voters: Vec<(NodeId, String)>,
    /// This node's voter id.
    pub me: NodeId,
    /// Whether this replica joins a running group: it starts with no
    /// configuration and takes it from the leader.
    pub joiner: bool,
}

impl PartialEq for StateConfig {
    fn eq(&self, other: &Self) -> bool {
        (&self.dir, &self.voters, self.me, self.joiner)
            == (&other.dir, &other.voters, other.me, other.joiner)
    }
}
impl Eq for StateConfig {}

/// What a node's state settings give: a replica to run, and whether the
/// plugins' registers live in the group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateSection {
    /// The replica this node runs, when the role is on.
    pub role: Option<StateConfig>,
    /// The group's members, when `serverless.state.backend` is `group`: a
    /// node that is not a voter reaches the group through them.
    pub group: Option<Vec<(NodeId, String)>>,
    /// Whether the catalog's registers live in the group
    /// (`serverless.state.metadata.backend` is `group`).
    pub metadata: bool,
    /// Whether node leases live in the group
    /// (`serverless.state.membership.backend` is `group`).
    pub members: bool,
    /// Whether shard heads and commits live in the group
    /// (`serverless.state.shards.backend` is `group`).
    pub shards: bool,
    /// The members the voter or seed list gives an address for,
    /// `(node id, host:port)`: reached there when no live lease names them.
    pub addresses: Vec<(String, String)>,
}

/// The state settings: the replica, and the register backend.
///
/// # Errors
/// A value is refused, `group` names no members, or see [`read_role`].
pub(in crate::boot) fn read(
    or: &dyn Fn(&str, &str) -> String,
    node_id: &str,
) -> Result<StateSection, String> {
    let role = read_role(or, node_id)?;
    let group = match or(settings::BACKEND.setting().key, "blob").as_str() {
        "blob" => None,
        "group" => {
            let text = or(settings::VOTERS.setting().key, "");
            let seeds = or(settings::JOIN.setting().key, "");
            let listed = if text.is_empty() { seeds } else { text };
            Some(settings::parse_seeds(&listed).map_err(|e| {
                format!(
                    "{}=group needs {}: {e}",
                    settings::BACKEND.setting().key,
                    settings::VOTERS.setting().key
                )
            })?)
        }
        other => {
            return Err(format!(
                "{}: [{other}] is not blob or group",
                settings::BACKEND.setting().key
            ));
        }
    };
    let metadata = match or(settings::METADATA_BACKEND.setting().key, "blob").as_str() {
        "blob" => false,
        "group" if group.is_some() => true,
        "group" => {
            return Err(format!(
                "{}=group needs {}=group",
                settings::METADATA_BACKEND.setting().key,
                settings::BACKEND.setting().key
            ));
        }
        other => {
            return Err(format!(
                "{}: [{other}] is not blob or group",
                settings::METADATA_BACKEND.setting().key
            ));
        }
    };
    let (named, listed) = match or(settings::VOTERS.setting().key, "") {
        voters if voters.is_empty() => {
            let key = settings::JOIN.setting().key;
            (key, or(key, ""))
        }
        voters => (settings::VOTERS.setting().key, voters),
    };
    let addresses = settings::parse_addresses(&listed).map_err(|e| format!("{named}: {e}"))?;
    let members = members_on_group(or, (metadata, group.as_deref()), &addresses)?;
    let shards = shards_on_group(or, members)?;
    Ok(StateSection {
        role,
        group,
        metadata,
        members,
        shards,
        addresses,
    })
}

/// Whether shard heads and commits live in the group; refused without the
/// leases there.
fn shards_on_group(or: &dyn Fn(&str, &str) -> String, members: bool) -> Result<bool, String> {
    let key = settings::SHARDS_BACKEND.setting().key;
    match or(key, "blob").as_str() {
        "blob" => Ok(false),
        "group" if members => Ok(true),
        "group" => Err(format!(
            "{key}=group needs {}=group",
            settings::MEMBERSHIP_BACKEND.setting().key
        )),
        other => Err(format!("{key}: [{other}] is not blob or group")),
    }
}

/// Whether leases live in the group; refused without the catalog there or
/// without an address for every listed member, by which voters are found
/// while no live lease names them.
fn members_on_group(
    or: &dyn Fn(&str, &str) -> String,
    (metadata, group): (bool, Option<&[(NodeId, String)]>),
    addresses: &[(String, String)],
) -> Result<bool, String> {
    let key = settings::MEMBERSHIP_BACKEND.setting().key;
    match or(key, "blob").as_str() {
        "blob" => Ok(false),
        "group" if !metadata => Err(format!(
            "{key}=group needs {}=group",
            settings::METADATA_BACKEND.setting().key
        )),
        "group" => {
            let unaddressed: Vec<&str> = group
                .unwrap_or_default()
                .iter()
                .map(|(_, node)| node.as_str())
                .filter(|node| !addresses.iter().any(|(n, _)| n == node))
                .collect();
            if unaddressed.is_empty() {
                Ok(true)
            } else {
                Err(format!(
                    "{key}=group needs an address for every voter (id=node_id@host:port); \
                     none for {unaddressed:?}"
                ))
            }
        }
        other => Err(format!("{key}: [{other}] is not blob or group")),
    }
}

/// The configuration, or `None` when the role is off.
///
/// # Errors
/// A value is refused, or the role is on and this node is not a voter, has
/// no voter list, or has no directory to keep a log in.
fn read_role(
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
    let mut resolved = settings::read(&values).map_err(|e| format!("{}: {}", e.key, e.message))?;
    // A backup bucket's own credentials are secrets, from the environment.
    let access = or("OSS_STATE_BACKUP_S3_ACCESS_KEY", "");
    if !access.is_empty() {
        let secret = or("OSS_STATE_BACKUP_S3_SECRET_KEY", "");
        resolved.backup.credentials = Some(oss_blob::Credentials::new(&access, &secret));
    }
    if !resolved.enabled {
        return Ok(None);
    }
    if resolved.member.platform.is_some()
        && (or("OSS_MEMBERSHIP_PROVIDER", "") != "kubernetes"
            || or("OSS_MEMBERSHIP_K8S_POD_NAME_IS_NODE_ID", "false") != "true")
    {
        return Err(
            "serverless.state.membership.source=platform needs OSS_MEMBERSHIP_PROVIDER=kubernetes \
             and OSS_MEMBERSHIP_K8S_POD_NAME_IS_NODE_ID=true"
                .to_owned(),
        );
    }
    let (join, voters_text) = (
        or(settings::JOIN.setting().key, ""),
        or(settings::VOTERS.setting().key, ""),
    );
    let joiner = !join.is_empty();
    if joiner && !voters_text.is_empty() {
        return Err("serverless.state.join and serverless.state.voters are exclusive".to_owned());
    }
    let (voters, me) = if joiner {
        let seeds = settings::parse_seeds(&join)
            .map_err(|e| format!("{}: {e}", settings::JOIN.setting().key))?;
        let me: NodeId = or(settings::ID.setting().key, "0")
            .parse()
            .map_err(|_| "serverless.state.id is not a number".to_owned())?;
        if me == 0 || seeds.iter().any(|(id, n)| *id == me || n == node_id) {
            return Err(
                "a joiner needs a non-zero serverless.state.id that no seed holds".to_owned(),
            );
        }
        (seeds, me)
    } else {
        let voters = settings::parse_voters(&voters_text)
            .map_err(|e| format!("{}: {e}", settings::VOTERS.setting().key))?;
        let me = voters
            .iter()
            .find(|(_, n)| n == node_id)
            .map(|(id, _)| *id)
            .ok_or_else(|| format!("node [{node_id}] is not in serverless.state.voters"))?;
        (voters, me)
    };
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
        joiner,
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
        read_role(&or, node)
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
    fn a_settings_file_and_an_argument_turn_the_role_on() {
        use crate::boot::persisted::node_settings::{Inputs, NodeSettings};
        let local = |k: &str| settings::SETTINGS.iter().any(|s| s.key == k);
        let args = ["-Eserverless.state.voters=1=a,2=b,3=c".to_owned()];
        let file = "serverless:\n  state:\n    enabled: true\n    dir: /tmp/s\n";
        let loaded = NodeSettings::load(&Inputs {
            args: &args,
            env: Vec::new(),
            file: Some(("opensearch.yml".to_owned(), file.to_owned())),
            is_persisted: &local,
            is_node_local: &local,
        })
        .unwrap();
        let or = |key: &str, default: &str| loaded.get(key).unwrap_or_else(|| default.to_owned());
        let config = read_role(&or, "b").unwrap().unwrap();
        assert_eq!((config.me, config.voters.len()), (2, 3));
        assert_eq!(config.dir, PathBuf::from("/tmp/s"));
    }

    #[test]
    fn the_platform_source_needs_the_kubernetes_provider_with_pod_names() {
        let mut v: Vec<(&str, &str)> = ON.to_vec();
        v.push(("serverless.state.membership.source", "platform"));
        v.push(("serverless.state.membership.platform.name_prefix", "state-"));
        let err = read_with(&v, "a").unwrap_err();
        assert!(err.contains("POD_NAME_IS_NODE_ID"), "{err}");
        v.push(("OSS_MEMBERSHIP_PROVIDER", "kubernetes"));
        assert!(read_with(&v, "a").is_err());
        v.push(("OSS_MEMBERSHIP_K8S_POD_NAME_IS_NODE_ID", "true"));
        assert!(read_with(&v, "a").unwrap().is_some());
    }

    #[test]
    fn a_joiner_takes_seeds_and_its_own_id_and_never_both_lists() {
        let join = [
            ("serverless.state.enabled", "true"),
            ("serverless.state.join", "1=a,2=b,3=c"),
            ("serverless.state.id", "4"),
            ("serverless.state.dir", "/tmp/s"),
        ];
        let c = read_with(&join, "d").unwrap().unwrap();
        assert_eq!((c.me, c.voters.len(), c.joiner), (4, 3, true));
        let mut both = join.to_vec();
        both.push(("serverless.state.voters", "1=a,2=b,3=c"));
        assert!(read_with(&both, "d").is_err());
        let mut taken = join.to_vec();
        taken[2] = ("serverless.state.id", "2");
        assert!(read_with(&taken, "d").is_err());
        assert!(read_with(&join[..2], "d").is_err());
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

    fn section(vars: &[(&str, &str)]) -> Result<StateSection, String> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        read(
            &|key: &str, default: &str| vars.get(key).cloned().unwrap_or(default.to_owned()),
            "data-1",
        )
    }

    #[test]
    fn the_group_backend_needs_members_and_a_data_node_need_not_be_a_voter() {
        assert_eq!(section(&[]).unwrap(), StateSection::default());
        let on = [
            ("serverless.state.backend", "group"),
            ("serverless.state.voters", "1=a,2=b,3=c"),
        ];
        let s = section(&on).unwrap();
        assert!(s.role.is_none());
        assert_eq!(s.group.map(|g| g.len()), Some(3));
        assert!(section(&[("serverless.state.backend", "group")]).is_err());
        assert!(section(&[("serverless.state.backend", "etcd")]).is_err());
        assert!(
            section(&[("serverless.state.backend", "blob")])
                .unwrap()
                .group
                .is_none()
        );
    }

    #[test]
    fn the_catalog_moves_to_the_group_only_with_the_plugins() {
        let on = [
            ("serverless.state.backend", "group"),
            ("serverless.state.voters", "1=a,2=b,3=c"),
            ("serverless.state.metadata.backend", "group"),
        ];
        assert!(section(&on).unwrap().metadata);
        assert!(!section(&on[..2]).unwrap().metadata, "blob by default");
        let alone = [("serverless.state.metadata.backend", "group")];
        let refused = section(&alone).unwrap_err();
        assert!(
            refused.contains("serverless.state.backend=group"),
            "{refused}"
        );
        let bad = [
            ("serverless.state.backend", "group"),
            ("serverless.state.voters", "1=a"),
            ("serverless.state.metadata.backend", "etcd"),
        ];
        assert!(section(&bad).is_err());
    }

    #[test]
    fn leases_on_the_group_need_the_catalog_there_and_every_voter_addressed() {
        let section = |extra: &[(&str, &str)]| {
            let mut vars: HashMap<String, String> = [
                ("serverless.state.backend", "group"),
                ("serverless.state.metadata.backend", "group"),
                (
                    "serverless.state.voters",
                    "1=a@a:9300,2=b@b:9300,3=c@c:9300",
                ),
            ]
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
            for (k, v) in extra {
                vars.insert((*k).to_owned(), (*v).to_owned());
            }
            let or =
                |key: &str, default: &str| vars.get(key).cloned().unwrap_or(default.to_owned());
            read(&or, "z")
        };
        assert!(!section(&[]).unwrap().members, "blob by default");
        let on = [("serverless.state.membership.backend", "group")];
        let ok = section(&on).unwrap();
        assert!(ok.members);
        assert_eq!(ok.addresses.len(), 3);
        let mut catalog_off = on.to_vec();
        catalog_off.push(("serverless.state.metadata.backend", "blob"));
        assert!(section(&catalog_off).is_err());
        let mut unaddressed = on.to_vec();
        unaddressed.push(("serverless.state.voters", "1=a@a:9300,2=b,3=c@c:9300"));
        let err = section(&unaddressed).unwrap_err();
        assert!(err.contains("\"b\""), "{err}");
        let mut bad = on.to_vec();
        bad[0] = ("serverless.state.membership.backend", "s3");
        assert!(section(&bad).is_err());
        // The shards' registers follow the leases onto the group, never alone.
        assert!(!ok.shards, "blob by default");
        let mut shards = on.to_vec();
        shards.push(("serverless.state.shards.backend", "group"));
        assert!(section(&shards).unwrap().shards);
        let alone = [("serverless.state.shards.backend", "group")];
        let err = section(&alone).unwrap_err();
        assert!(
            err.contains("serverless.state.membership.backend=group"),
            "{err}"
        );
        shards[1] = ("serverless.state.shards.backend", "etcd");
        assert!(section(&shards).is_err());
    }
}
