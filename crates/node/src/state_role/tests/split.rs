//! A range split over the real transport: three nodes, a root group, a
//! data range that splits into a child each replica cuts for itself
//! (`#[cfg(test)]`, docs/specs/ebs-state-role AC-32).

use super::*;
use oss_state::Kv;
use oss_state::command::{Query, Reply};
use oss_state::ranges::{RangeStore, SplitOutcome};
use oss_state::wire::Request;

const ROOT: u64 = 1;
const CHILD: u64 = (GROUP << 32) | 8;

pub(super) fn started(cluster: &Cluster) -> RangeStore<super::super::NodeGroups> {
    // The root group starts empty on every node at once: nothing it could
    // lose.
    let replicas: Vec<NodeId> = cluster.names.iter().map(|(id, _)| *id).collect();
    for m in &cluster.members {
        let starter = m.starter.as_ref().expect("starter");
        starter
            .start(ROOT, &replicas, Some(&Kv::new(Config::default().max_bytes)))
            .expect("root");
    }
    // Range operations are taken from the group's own members only: the
    // driver speaks as the first node.
    let groups = super::super::NodeGroups::new(
        cluster.names.clone(),
        link(&cluster.addresses, &identity(&node_name(0), "e0")),
        ClientSettings {
            deadline: Duration::from_secs(20),
            attempt: Duration::from_secs(10),
            ..ClientSettings::default()
        },
    );
    RangeStore::new(groups)
}

pub(super) fn retry<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now().checked_add(Duration::from_secs(30)).unwrap();
    while Instant::now() < until {
        if let Some(v) = f() {
            return v;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out: {what}");
}

#[test]
fn a_range_splits_and_every_replica_serves_the_child_it_cut() {
    let cluster = Cluster::new("split", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    // A node that is not a member of the group cannot change its range.
    let outsider = super::super::NodeGroups::new(
        cluster.names.clone(),
        link(&cluster.addresses, &identity("client", "ec")),
        ClientSettings {
            deadline: Duration::from_secs(5),
            attempt: Duration::from_secs(2),
            ..ClientSettings::default()
        },
    );
    let init = Request::Op(oss_state::Op::Range(oss_state::range::RangeOp::Init {
        start: String::new(),
        end: None,
    }));
    let refused = oss_state::ranges::Groups::exchange(&outsider, GROUP, &init);
    assert!(!matches!(refused, Some(Reply::Done)), "{refused:?}");
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    for k in ["a", "b", "c", "m", "n", "z"] {
        retry("a write", || store.create(k, k.as_bytes()).ok());
    }
    retry("begin", || {
        store.begin_split(GROUP, "m", CHILD, vec![0, 1, 2]).ok()
    });
    let out = retry("finish", || match store.finish_split(GROUP) {
        Ok(SplitOutcome::Committed) => Some(SplitOutcome::Committed),
        _ => None,
    });
    assert_eq!(out, SplitOutcome::Committed);
    for k in ["a", "m", "z"] {
        let got = retry("a read", || store.read(k, &mut [0u8; 8]).ok());
        let _ = got;
    }
    retry("a write above the split", || store.create("n2", b"v").ok());
    retry("a write below the split", || store.create("b2", b"v").ok());
    // Every node holds the child group, in a directory of its own.
    for m in &cluster.members {
        assert!(m.groups.get(CHILD).is_some());
    }
    // Only the child holds the upper half.
    let ask = Request::Query(Query::Range);
    let parent = retry("range", || {
        let g = super::super::Group::new(
            GROUP,
            cluster.names.clone(),
            link(&cluster.addresses, &identity("client", "ec")),
            ClientSettings::default(),
        );
        match oss_state::store::Exchange::exchange(&g, &ask) {
            Some(Reply::Range(r)) => Some(r),
            _ => None,
        }
    });
    assert_eq!(parent.end.as_deref(), Some("m"));
    let all = retry("a listing", || {
        let mut keys = Vec::new();
        store
            // LIST: the in-memory groups, no object store.
            .list("", None, 100, &mut |k, _| keys.push(k.to_owned()))
            .ok()
            .map(|_| keys)
    });
    assert_eq!(all, ["a", "b", "b2", "c", "m", "n", "n2", "z"]);
}

#[test]
fn a_range_that_fills_is_split_by_its_leader_and_loses_no_key() {
    use super::super::{NodeGroups, SplitSettings, Splitter};
    // Registers fill the group's 6 KB at about 3 KB, half of it.
    let cluster = Cluster::with_cap("autosplit", settings(), 6_000);
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    let splitters: Vec<Splitter> = (0..3)
        .map(|i| {
            let groups = NodeGroups::new(
                cluster.names.clone(),
                link(
                    &cluster.addresses,
                    &identity(&node_name(i), &format!("e{i}")),
                ),
                ClientSettings {
                    deadline: Duration::from_secs(20),
                    attempt: Duration::from_secs(10),
                    ..ClientSettings::default()
                },
            );
            Splitter::start(
                Arc::clone(&cluster.members[i].groups),
                RangeStore::new(groups),
                SplitSettings {
                    enabled: true,
                    percent: 50,
                    check: Duration::from_millis(200),
                    cooldown: Duration::from_secs(600),
                    max_groups: 8,
                    write_rate: 0,
                },
            )
            .expect("splitter")
        })
        .collect();
    let keys: Vec<String> = (0..30)
        .map(|i| format!("t/{}/{i:02}", ["a", "b", "c"][i % 3]))
        .collect();
    for k in &keys {
        retry("a write", || store.create(k, &[7u8; 60]).ok());
    }
    // The leader splits the range, and every node runs the child.
    let child = retry("a child", || {
        cluster.members[0]
            .groups
            .ids()
            .into_iter()
            .find(|id| *id != ROOT && *id != GROUP)
    });
    for m in &cluster.members {
        retry("the child on a node", || m.groups.get(child));
    }
    let mut sorted = keys.clone();
    sorted.sort();
    let all = retry("a listing", || {
        let mut got = Vec::new();
        // LIST: the in-memory groups, no object store.
        store
            .list("", None, 100, &mut |k, _| got.push(k.to_owned()))
            .ok()
            .map(|_| got)
            .filter(|g| g.len() == sorted.len())
    });
    assert_eq!(all, sorted);
    for k in &keys {
        retry("a read", || store.read(k, &mut [0u8; 64]).ok().flatten());
    }
    for s in &splitters {
        s.stop();
    }
}

#[test]
fn a_split_taken_back_drops_the_child_on_every_node() {
    let cluster = Cluster::new("splitback", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    for k in ["a", "n"] {
        retry("a write", || store.create(k, k.as_bytes()).ok());
    }
    retry("begin", || {
        store.begin_split(GROUP, "m", CHILD, vec![0, 1, 2]).ok()
    });
    // The child starts everywhere, but nothing registers it in the root map.
    for m in &cluster.members {
        retry("the child on a node", || m.groups.get(CHILD));
    }
    let out = retry("abort", || store.abort_split(GROUP).ok());
    assert_eq!(out, SplitOutcome::Cancelled);
    for m in &cluster.members {
        retry("the child gone", || {
            m.groups.get(CHILD).is_none().then_some(())
        });
        let dir = super::super::ChildStarter::dir_of(&m.dir, CHILD);
        retry("its directory gone", || (!dir.exists()).then_some(()));
    }
    // The range serves its whole span again.
    retry("a write above the cut", || store.create("n2", b"v").ok());
}

#[test]
fn a_replica_that_missed_the_cut_starts_as_a_joiner_and_catches_up() {
    let cluster = Cluster::new("rejoin", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    for k in ["a", "m", "n", "z"] {
        retry("a write", || store.create(k, k.as_bytes()).ok());
    }
    // Node 2 cannot make the child's directory when the split is announced,
    // so it never cuts its own copy.
    let blocker = super::super::ChildStarter::dir_of(&cluster.members[2].dir, CHILD);
    std::fs::write(&blocker, b"in the way").expect("blocker");
    retry("begin", || {
        store.begin_split(GROUP, "m", CHILD, vec![0, 1, 2]).ok()
    });
    retry("finish", || match store.finish_split(GROUP) {
        Ok(SplitOutcome::Committed) => Some(()),
        _ => None,
    });
    for m in &cluster.members[..2] {
        retry("the child on a node", || m.groups.get(CHILD));
    }
    assert!(cluster.members[2].groups.get(CHILD).is_none());
    // The way is clear: the child's leader keeps sending to node 2, which
    // starts the group empty as a joiner, and the leader brings it up.
    std::fs::remove_file(&blocker).expect("unblock");
    let service = retry("the child on the missed node", || {
        cluster.members[2].groups.get(CHILD)?.slot.get()
    });
    retry("its configuration and data", || {
        (service.voters().len() == 3 && service.status().applied >= 2).then_some(())
    });
    retry("a write to the child", || store.create("p", b"v").ok());
}

#[test]
fn a_replica_never_told_of_a_split_starts_the_child_the_root_names() {
    let cluster = Cluster::new("untold", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    for k in ["a", "m", "n", "z"] {
        retry("a write", || store.create(k, k.as_bytes()).ok());
    }
    let blocker = super::super::ChildStarter::dir_of(&cluster.members[2].dir, CHILD);
    std::fs::write(&blocker, b"in the way").expect("blocker");
    retry("begin", || {
        store.begin_split(GROUP, "m", CHILD, vec![0, 1, 2]).ok()
    });
    retry("finish", || match store.finish_split(GROUP) {
        Ok(SplitOutcome::Committed) => Some(()),
        _ => None,
    });
    // Node 2 forgets that it was ever told: only the root's map vouches.
    let starter = cluster.members[2].starter.as_ref().expect("starter");
    starter.known.lock().unwrap().clear();
    std::fs::remove_file(&blocker).expect("unblock");
    let service = retry("the child on the untold node", || {
        cluster.members[2].groups.get(CHILD)?.slot.get()
    });
    retry("its configuration", || {
        (service.voters().len() == 3).then_some(())
    });
}

#[test]
fn a_group_the_root_does_not_name_is_never_started_for_a_stranger_frame() {
    use super::super::handlers::Joiner;
    let cluster = Cluster::new("junk", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let _store = started(&cluster);
    let starter = cluster.members[2].starter.as_ref().expect("starter");
    for _ in 0..50 {
        starter.join((GROUP << 32) | 99, &node_name(0));
        starter.join((GROUP << 32) | 98, "a-stranger");
    }
    std::thread::sleep(Duration::from_millis(1500));
    assert!(cluster.members[2].groups.get((GROUP << 32) | 99).is_none());
    assert!(cluster.members[2].groups.get((GROUP << 32) | 98).is_none());
}

#[test]
fn a_child_on_disk_that_the_root_never_named_is_dropped_and_its_id_stays_refused() {
    let cluster = Cluster::new("orphan", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let _store = started(&cluster);
    let orphan = (GROUP << 32) | 77;
    let starter = cluster.members[2].starter.as_ref().expect("starter");
    let empty = Kv::new(Config::default().max_bytes);
    starter
        .start(orphan, &[0, 1, 2], Some(&empty))
        .expect("orphan");
    assert!(cluster.members[2].groups.get(orphan).is_some());
    starter.reconcile(vec![orphan]);
    retry("the orphan dropped", || {
        cluster.members[2]
            .groups
            .get(orphan)
            .is_none()
            .then_some(())
    });
    let dir = super::super::ChildStarter::dir_of(&cluster.members[2].dir, orphan);
    // The group leaves the set before its directory is deleted: wait for
    // the end of the drop, which is the marker left behind.
    retry("the directory deleted", || {
        (!dir.exists() && super::super::marker_of(&dir).exists()).then_some(())
    });
    assert!(starter.start(orphan, &[0, 1, 2], Some(&empty)).is_ok());
    assert!(cluster.members[2].groups.get(orphan).is_none());
}

#[test]
fn only_the_roots_own_members_change_its_map() {
    let cluster = Cluster::new("rootauth", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let _store = started(&cluster);
    let outsider = super::super::NodeGroups::new(
        cluster.names.clone(),
        link(&cluster.addresses, &identity("client", "ec")),
        ClientSettings {
            deadline: Duration::from_secs(5),
            attempt: Duration::from_secs(2),
            ..ClientSettings::default()
        },
    );
    let write = Request::Op(oss_state::Op::Create {
        key: "ranges/x".into(),
        value: vec![0; 8],
        rand: 5,
    });
    let refused = oss_state::ranges::Groups::exchange(&outsider, ROOT, &write);
    assert!(!matches!(refused, Some(Reply::Swap(_))), "{refused:?}");
    // Not even the first range's own key, with its own value.
    let first = Request::Op(oss_state::Op::Create {
        key: "ranges/".into(),
        value: GROUP.to_le_bytes().to_vec(),
        rand: 6,
    });
    let refused = oss_state::ranges::Groups::exchange(&outsider, ROOT, &first);
    assert!(!matches!(refused, Some(Reply::Swap(_))), "{refused:?}");
    // A member's write is shaped like a map entry or it is turned away.
    for (key, value) in [
        ("ranges/y", vec![1u8; 3]),
        ("other", vec![0u8; 8]),
        ("ranges/", vec![9u8; 8]),
    ] {
        let op = Request::Op(oss_state::Op::Create {
            key: key.into(),
            value,
            rand: 7,
        });
        let got = oss_state::ranges::Groups::exchange(_store.groups(), ROOT, &op);
        assert!(!matches!(got, Some(Reply::Swap(_))), "{key}: {got:?}");
    }
    let read = Request::Query(Query::Get {
        key: "ranges/x".into(),
    });
    retry("an outsider's read", || {
        matches!(
            oss_state::ranges::Groups::exchange(&outsider, ROOT, &read),
            Some(Reply::Value(None))
        )
        .then_some(())
    });
}

pub(super) fn member_drivers(cluster: &Cluster, n: usize) -> Vec<super::super::MemberDriver> {
    member_drivers_from(cluster, n, None)
}

pub(super) fn member_drivers_from(
    cluster: &Cluster,
    n: usize,
    platform: Option<super::super::Platform>,
) -> Vec<super::super::MemberDriver> {
    member_drivers_with(cluster, n, platform, Default::default())
}

pub(super) fn member_drivers_with(
    cluster: &Cluster,
    n: usize,
    platform: Option<super::super::Platform>,
    replace: crate::state_role::settings::Replace,
) -> Vec<super::super::MemberDriver> {
    (0..n)
        .map(|i| {
            let names = cluster.names.clone();
            let peer = link(
                &cluster.addresses,
                &identity(&node_name(i), &format!("e{i}")),
            );
            let roots: Arc<dyn super::super::Roots> = Arc::new(super::super::RootsOver::new(
                Arc::new(RangeStore::new(super::super::NodeGroups::new(
                    names.clone(),
                    Arc::clone(&peer) as _,
                    ClientSettings::default(),
                ))),
            ));
            super::super::MemberDriver::start(
                Arc::clone(&cluster.members[i].groups),
                Arc::new(super::super::NodeGroups::new(
                    names,
                    peer as _,
                    ClientSettings::default(),
                )),
                roots,
                i as NodeId,
                super::super::MemberSettings {
                    auto: true,
                    every: Duration::from_millis(200),
                    platform: platform.clone(),
                    replace,
                },
            )
            .expect("driver")
        })
        .collect()
}

pub(super) fn members_of(cluster: &Cluster, group: u64) -> Option<oss_state::members::Members> {
    use oss_state::ranges::Groups;
    let peer = super::super::NodeGroups::new(
        cluster.names.clone(),
        link(&cluster.addresses, &identity(&node_name(0), "e0")),
        ClientSettings::default(),
    );
    match peer.exchange(group, &Request::Query(Query::Members)) {
        Some(Reply::Members(bytes)) => oss_state::members::Members::decode(bytes.get(1..)?),
        _ => None,
    }
}

#[test]
fn a_data_group_lets_go_of_a_voter_the_root_removed() {
    use oss_state::ranges::Groups;
    let cluster = Cluster::new("follow", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    let drivers = member_drivers(&cluster, 3);
    // Nothing changes while the root and the group agree.
    std::thread::sleep(Duration::from_millis(800));
    let before = members_of(&cluster, GROUP).expect("members");
    assert_eq!(before.voters.len(), 3);
    assert!(before.learners.is_empty());
    // The root removes a voter that does not lead the data group.
    let root = store.groups();
    let leader = cluster.leader().unwrap_or(0);
    let victim = (0..3).find(|i| *i != leader).unwrap() as NodeId;
    retry("a root member change", || {
        let op = oss_state::Op::Member(oss_state::members::MemberOp::Remove { id: victim });
        match root.exchange(ROOT, &Request::Op(op)) {
            Some(Reply::Done) => Some(()),
            _ => None,
        }
    });
    // The data group lets it go too, with nobody asking it to.
    retry("the removal in the data group", || {
        members_of(&cluster, GROUP)
            .filter(|m| !m.voters.contains(&victim) && m.removed.contains(&victim))
            .map(|_| ())
    });
    for d in &drivers {
        d.stop();
    }
}

#[path = "split_hot.rs"]
mod hot;

#[path = "split_load.rs"]
mod load;
