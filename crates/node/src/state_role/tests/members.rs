//! Membership change over the real transport (`#[cfg(test)]`).

use super::*;

// Asks the leader for a member change until it answers `Done`.
fn change(cluster: &Cluster, op: oss_state::members::MemberOp) {
    let until = Instant::now().checked_add(Duration::from_secs(30)).unwrap();
    while Instant::now() < until {
        if let Some(service) = cluster.leader().and_then(|l| cluster.members[l].slot.get()) {
            let reply = service.call(
                oss_state::wire::Request::Op(oss_state::Op::Member(op.clone())),
                Duration::from_secs(5),
            );
            match reply {
                oss_state::Reply::Done => return,
                oss_state::Reply::NotLeader(_)
                | oss_state::Reply::Busy
                | oss_state::Reply::Ambiguous
                | oss_state::Reply::Refused(_) => {}
                other => panic!("{op:?} answered {other:?}"),
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("{op:?} was not accepted in time");
}

#[test]
fn a_joiner_is_added_promoted_and_a_voter_removed_while_the_group_keeps_serving() {
    use oss_state::members::MemberOp;
    let mut cluster = Cluster::with_spares("members", settings(), 1);
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = cluster.client();
    for i in 0..20 {
        store.create(&format!("m/{i:02}"), &[i as u8; 40]).unwrap();
    }
    cluster.start_joiner(3);
    change(
        &cluster,
        MemberOp::AddLearner {
            id: 3,
            node: node_name(3),
        },
    );
    cluster.wait("the learner to catch up", |c| {
        let lead = c
            .leader()
            .and_then(|l| c.status(l))
            .map_or(0, |s| s.applied);
        c.status(3).is_some_and(|s| s.applied >= lead && lead > 0)
    });
    change(&cluster, MemberOp::Promote { id: 3 });
    // Remove a voter that is not the leader's own replica.
    let victim = (0..3).find(|i| Some(*i) != cluster.leader()).unwrap();
    change(
        &cluster,
        MemberOp::Remove {
            id: victim as NodeId,
        },
    );
    cluster.wait("the removed replica to stop", |c| {
        // A removed replica's service is no longer handed out.
        c.members[victim].slot.get().is_none()
    });
    // A call to the removed replica is turned away at once, not parked.
    let gone = cluster.members[victim].slot.clear().expect("service");
    assert!(matches!(
        gone.call(
            oss_state::wire::Request::Op(oss_state::Op::Noop),
            Duration::from_secs(5)
        ),
        oss_state::Reply::NotLeader(None)
    ));
    cluster.members[victim].slot.set(gone);
    // Its directory is marked, and is not opened again.
    cluster.stop(victim);
    let reopened = Host::open(
        victim as NodeId,
        Vec::new(),
        Config::default(),
        settings(),
        FsDisk::open(&cluster.members[victim].dir).expect("disk"),
    );
    assert!(
        reopened.is_err(),
        "a removed replica's directory opened again"
    );
    // The group serves with the joiner in the removed one's place.
    let names: Vec<(NodeId, String)> = (0..4)
        .filter(|i| *i != victim)
        .map(|i| (i as NodeId, node_name(i)))
        .collect();
    let store = GroupClient::open(
        GROUP,
        names,
        link(&cluster.addresses, &identity("client", "ec")),
        ClientSettings {
            deadline: Duration::from_secs(20),
            attempt: Duration::from_secs(10),
            ..ClientSettings::default()
        },
    );
    store.create("after", b"v").unwrap();
    let mut buf = [0u8; 64];
    assert!(store.read("m/05", &mut buf).unwrap().is_some());
    assert!(store.read("after", &mut buf).unwrap().is_some());
}

#[test]
fn a_leader_that_removes_itself_hands_the_group_over_without_waiting_long() {
    use oss_state::members::MemberOp;
    let cluster = Cluster::new("selfremove", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = cluster.client();
    store.create("s/1", b"v").unwrap();
    let old = cluster.leader().unwrap();
    change(&cluster, MemberOp::Remove { id: old as NodeId });
    cluster.wait("the old leader to stop", |c| {
        c.members[old].slot.get().is_none()
            || c.members[old].slot.get().is_some_and(|s| s.removed())
    });
    cluster.wait("another leader", |c| c.leader().is_some_and(|l| l != old));
    let names: Vec<(NodeId, String)> = (0..3)
        .filter(|i| *i != old)
        .map(|i| (i as NodeId, node_name(i)))
        .collect();
    let store = GroupClient::open(
        GROUP,
        names,
        link(&cluster.addresses, &identity("client", "ec")),
        ClientSettings {
            deadline: Duration::from_secs(20),
            attempt: Duration::from_secs(10),
            ..ClientSettings::default()
        },
    );
    store.create("s/2", b"v").unwrap();
    let mut buf = [0u8; 8];
    assert!(store.read("s/1", &mut buf).unwrap().is_some());
}

#[test]
fn a_fourth_node_the_root_adds_joins_the_data_group_with_nobody_asking() {
    use super::split::{member_drivers, retry};
    use oss_state::members::MemberOp;
    use oss_state::ranges::Groups;
    let mut cluster = Cluster::with_spares("fourth", settings(), 1);
    cluster.wait("a leader", |c| c.leader().is_some());
    for i in 0..3 {
        let replicas: Vec<NodeId> = cluster.names.iter().map(|(id, _)| *id).collect();
        cluster.members[i]
            .starter
            .as_ref()
            .expect("starter")
            .start(
                1,
                &replicas,
                Some(&oss_state::Kv::new(Config::default().max_bytes)),
            )
            .expect("root");
    }
    let groups = oss_state::ranges::RangeStore::new(super::super::NodeGroups::new(
        cluster.names.clone(),
        link(&cluster.addresses, &identity(&node_name(0), "e0")),
        ClientSettings {
            deadline: Duration::from_secs(20),
            attempt: Duration::from_secs(10),
            ..ClientSettings::default()
        },
    ));
    retry("bootstrap", || groups.bootstrap(GROUP).ok());
    // The new node runs the root and the data group as a joiner; the root's
    // own configuration is changed by hand, the data group's follows.
    cluster.start_joiner(3);
    cluster.members[3]
        .starter
        .as_ref()
        .expect("starter")
        .start_as(1, &[], None, true)
        .expect("root joiner");
    let root = groups.groups();
    let ask = |op: MemberOp| {
        retry("a root member change", || {
            match root.exchange(
                1,
                &oss_state::wire::Request::Op(oss_state::Op::Member(op.clone())),
            ) {
                Some(oss_state::Reply::Done) => Some(()),
                _ => None,
            }
        })
    };
    ask(MemberOp::AddLearner {
        id: 3,
        node: node_name(3),
    });
    retry("the root learner to catch up", || {
        let s = cluster.members[3].groups.get(1)?.slot.get()?.status();
        (s.applied > 1).then_some(())
    });
    ask(MemberOp::Promote { id: 3 });
    let drivers = member_drivers(&cluster, 3);
    retry("the data group to take the new voter", || {
        super::split::members_of(&cluster, GROUP)
            .filter(|m| m.voters.contains(&3))
            .map(|_| ())
    });
    for d in &drivers {
        d.stop();
    }
}

#[test]
fn a_wanted_members_register_brings_the_root_group_to_a_fourth_voter_by_itself() {
    use super::split::{member_drivers, retry};
    let mut cluster = Cluster::with_spares("wanted", settings(), 1);
    cluster.wait("a leader", |c| c.leader().is_some());
    for i in 0..3 {
        let replicas: Vec<NodeId> = cluster.names.iter().map(|(id, _)| *id).collect();
        cluster.members[i]
            .starter
            .as_ref()
            .expect("starter")
            .start(
                1,
                &replicas,
                Some(&oss_state::Kv::new(Config::default().max_bytes)),
            )
            .expect("root");
    }
    let groups = oss_state::ranges::RangeStore::new(super::super::NodeGroups::new(
        cluster.names.clone(),
        link(&cluster.addresses, &identity(&node_name(0), "e0")),
        ClientSettings {
            deadline: Duration::from_secs(20),
            attempt: Duration::from_secs(10),
            ..ClientSettings::default()
        },
    ));
    retry("bootstrap", || groups.bootstrap(GROUP).ok());
    cluster.start_joiner(3);
    cluster.members[3]
        .starter
        .as_ref()
        .expect("starter")
        .start_as(1, &[], None, true)
        .expect("root joiner");
    // The operator sets the wanted members through the admin: the three and
    // the new one.
    let mut wanted = cluster.names.clone();
    wanted.push((3, node_name(3)));
    let admin = super::super::StateAdmin::new(super::super::NodeGroups::new(
        cluster.names.clone(),
        link(&cluster.addresses, &identity(&node_name(0), "e0")),
        ClientSettings {
            deadline: Duration::from_secs(20),
            attempt: Duration::from_secs(10),
            ..ClientSettings::default()
        },
    ));
    assert_eq!(admin.set(b"junk"), Err(super::super::AdminError::Invalid));
    retry("the wanted members", || {
        admin.set(&super::super::encode_desired(&wanted)).ok()
    });
    let shown = admin.describe().expect("describe");
    assert!(shown.contains("\"wanted\":[{\"id\":0"), "{shown}");
    // A second write replaces the first (a swap over the generation read).
    retry("a second write", || {
        admin.set(&super::super::encode_desired(&wanted)).ok()
    });
    let drivers = member_drivers(&cluster, 3);
    retry("the root group to hold the fourth voter", || {
        super::split::members_of(&cluster, 1)
            .filter(|m| m.voters.contains(&3))
            .map(|_| ())
    });
    for d in &drivers {
        d.stop();
    }
}

#[test]
fn a_group_whose_driver_failed_is_torn_down_and_opened_again_from_its_disk() {
    use super::split::{retry, started};
    let cluster = Cluster::new("restart", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    let starter = cluster.members[2].starter.as_ref().expect("starter");
    let before = cluster.members[2].groups.get(1).expect("root").slot.get();
    let before = before.expect("service");
    assert_eq!(starter.restart_failed(), 0, "nothing failed yet");
    before.poison();
    assert!(before.failed());
    assert_eq!(
        starter.health().read(),
        crate::state_role::Reading::default()
    );
    // The first pass tears the failed driver down and opens the directory
    // again at once.
    assert_eq!(starter.restart_failed(), 1);
    let now = cluster.members[2]
        .groups
        .get(1)
        .expect("root")
        .slot
        .get()
        .expect("service");
    assert!(!now.failed() && !Arc::ptr_eq(&now, &before));
    // Down for no time at all, one restart counted.
    let r = starter.health().read();
    assert_eq!((r.down, r.restarts), (0, 1));
    // It holds what it held: the map still names the range.
    retry("the map read", || {
        let ids = store.map_ids().ok()?;
        ids.contains(&GROUP).then_some(())
    });
    retry("the restarted replica to follow", || {
        let s = cluster.members[2].groups.get(1)?.slot.get()?.status();
        (s.applied > 1).then_some(())
    });
}

#[test]
fn a_group_that_cannot_be_opened_again_stays_down_and_keeps_its_directory() {
    use super::split::{retry, started};
    let cluster = Cluster::new("restartfail", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let _store = started(&cluster);
    let starter = cluster.members[2].starter.as_ref().expect("starter");
    let service = cluster.members[2]
        .groups
        .get(1)
        .and_then(|g| g.slot.get())
        .expect("root");
    // A directory that lost its identity is refused: the replica ran here.
    let dir = super::super::ChildStarter::dir_of(&cluster.members[2].dir, 1);
    retry("the marker", || {
        super::super::marker_of(&dir).exists().then_some(())
    });
    std::fs::remove_file(dir.join("identity")).expect("identity");
    service.poison();
    assert_eq!(starter.restart_failed(), 0, "refused, not started");
    // A group that stays down is reported, and keeps counting up.
    let r = starter.health().read();
    assert_eq!((r.down, r.restarts), (1, 0));
    std::thread::sleep(Duration::from_millis(20));
    assert!(starter.health().read().longest_down_ms >= 20);
    assert!(cluster.members[2].groups.get(1).is_none(), "out of the set");
    // The pause after a failed try has not passed.
    assert_eq!(starter.restart_failed(), 0);
    assert!(cluster.members[2].groups.get(1).is_none());
    // A refused restart deletes nothing.
    assert!(dir.exists() && super::super::marker_of(&dir).exists());
    // Dropped while down: no longer reported, not counted as a restart.
    starter.drop_child(1);
    let r = starter.health().read();
    assert_eq!((r.down, r.restarts), (0, 0));
}

#[test]
fn a_platform_listing_grows_the_root_group_after_it_held_still_and_never_removes() {
    use super::split::{member_drivers_from, members_of, retry};
    let mut cluster = Cluster::with_spares("platform", settings(), 1);
    cluster.wait("a leader", |c| c.leader().is_some());
    for i in 0..3 {
        let replicas: Vec<NodeId> = cluster.names.iter().map(|(id, _)| *id).collect();
        cluster.members[i]
            .starter
            .as_ref()
            .expect("starter")
            .start(
                1,
                &replicas,
                Some(&oss_state::Kv::new(Config::default().max_bytes)),
            )
            .expect("root");
    }
    let groups = oss_state::ranges::RangeStore::new(super::super::NodeGroups::new(
        cluster.names.clone(),
        link(&cluster.addresses, &identity(&node_name(0), "e0")),
        ClientSettings {
            deadline: Duration::from_secs(20),
            attempt: Duration::from_secs(10),
            ..ClientSettings::default()
        },
    ));
    retry("bootstrap", || groups.bootstrap(GROUP).ok());
    cluster.start_joiner(3);
    cluster.members[3]
        .starter
        .as_ref()
        .expect("starter")
        .start_as(1, &[], None, true)
        .expect("root joiner");
    let listing: Arc<std::sync::Mutex<Option<Vec<String>>>> = Arc::new(std::sync::Mutex::new(None));
    // The platform lists the three voters and a fourth pod; the node ids
    // are the ordinals (first id 0) and the target is four voters.
    let platform = super::super::Platform {
        voters: 4,
        prefix: "n".to_owned(),
        first_id: 0,
        stable: Duration::from_millis(300),
        view: Arc::new({
            let listing = Arc::clone(&listing);
            move || listing.lock().expect("listing").clone()
        }),
    };
    let drivers = member_drivers_from(&cluster, 3, Some(platform));
    // No listing (older than the view's age) changes nothing, however long.
    std::thread::sleep(Duration::from_millis(1_200));
    let before = members_of(&cluster, 1).expect("members");
    assert_eq!((before.voters.len(), before.learners.len()), (3, 0));
    *listing.lock().expect("listing") = Some(["n0", "n1", "n2", "n3"].map(str::to_owned).to_vec());
    retry("the root group to hold the fourth voter", || {
        members_of(&cluster, 1)
            .filter(|m| m.voters.contains(&3) && m.voters.len() == 4)
            .map(|_| ())
    });
    // The listing losing a pod later removes nobody: only adds.
    let held = members_of(&cluster, 1).expect("members");
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        members_of(&cluster, 1).expect("members").voters,
        held.voters
    );
    for d in &drivers {
        d.stop();
    }
}
