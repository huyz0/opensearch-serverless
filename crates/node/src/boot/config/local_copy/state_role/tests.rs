//! The state role's node settings read into a section: the replica, the
//! backends and the `ebs` profile.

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
        let or = |key: &str, default: &str| vars.get(key).cloned().unwrap_or(default.to_owned());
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

#[test]
fn the_ebs_profile_puts_every_backend_on_the_group_unless_one_is_set() {
    let addressed = (
        "serverless.state.voters",
        "1=a@a:9300,2=b@b:9300,3=c@c:9300",
    );
    let ebs = ("serverless.state.profile", "ebs");
    let s = section(&[ebs, addressed]).unwrap();
    assert!(
        s.group.is_some() && s.metadata && s.members && s.shards,
        "{s:?}"
    );
    // An explicit backend still wins.
    let s = section(&[ebs, addressed, ("serverless.state.shards.backend", "blob")]).unwrap();
    assert!(s.members && !s.shards, "{s:?}");
    // Leases on the group need every voter's address: refused, never blob.
    let err = section(&[ebs, ("serverless.state.voters", "1=a,2=b,3=c")]).unwrap_err();
    assert!(err.contains("address for every voter"), "{err}");
    assert!(section(&[("serverless.state.profile", "hybrid"), addressed]).is_err());
    // No profile: every backend stays in the object store.
    let s = section(&[addressed]).unwrap();
    assert!(s.group.is_none() && !s.metadata && !s.members && !s.shards);
}
