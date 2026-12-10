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
