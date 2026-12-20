//! Quiet groups over the real transport (`#[cfg(test)]`, ADR 0909 P5,
//! docs/specs/ebs-state-role AC-51): three nodes whose data group goes
//! quiet when idle, stays quiet under the member driver's passes, wakes for
//! a call, elects again on the first call after its leader stopped, and
//! by itself once its leader's node leaves the fleet view.

use super::*;

// Three nodes restarted with quiet data groups (the cluster starts its
// replicas before a test can set the ticks).
fn quiet_cluster(tag: &str) -> Cluster {
    let mut cluster = Cluster::new(tag, settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    cluster.quiet = 10;
    for i in 0..3 {
        cluster.stop(i);
        cluster.start(i);
    }
    cluster.wait("a leader again", |c| c.leader().is_some());
    cluster
}

fn all_quiet(c: &Cluster) -> bool {
    (0..3).all(|i| c.status(i).is_some_and(|s| s.quiet))
}

#[test]
fn an_idle_group_goes_quiet_wakes_for_a_call_and_goes_quiet_again() {
    let cluster = quiet_cluster("quiet-wake");
    let store = cluster.client();
    store.create("a", b"1").unwrap();
    cluster.wait("every replica quiet", all_quiet);
    // Quiet means quiet: nothing moves for a while.
    let applied: Vec<u64> = (0..3).map(|i| cluster.status(i).unwrap().applied).collect();
    std::thread::sleep(Duration::from_millis(600));
    assert!(all_quiet(&cluster));
    let after: Vec<u64> = (0..3).map(|i| cluster.status(i).unwrap().applied).collect();
    assert_eq!(applied, after);
    let mut buf = [0_u8; 8];
    assert_eq!(store.read("a", &mut buf).unwrap().map(|r| r.len), Some(1));
    store.create("b", b"2").unwrap();
    cluster.wait("quiet again", all_quiet);
}

#[test]
fn a_quiet_group_whose_leader_stopped_answers_the_next_call() {
    let mut cluster = quiet_cluster("quiet-failover");
    let store = cluster.client();
    store.create("a", b"1").unwrap();
    cluster.wait("every replica quiet", all_quiet);
    let old = cluster.leader().unwrap();
    cluster.stop(old);
    // Nobody notices while nobody asks.
    std::thread::sleep(Duration::from_millis(500));
    assert!(cluster.leader().is_none());
    store.create("b", b"2").unwrap();
    assert!(cluster.leader().is_some_and(|l| l != old));
}

#[test]
fn a_quiet_group_whose_leaders_node_leaves_the_fleet_elects_with_no_call() {
    let mut cluster = quiet_cluster("quiet-gone");
    cluster.client().create("a", b"1").unwrap();
    cluster.wait("every replica quiet", all_quiet);
    let old = cluster.leader().unwrap();
    cluster.stop(old);
    // Its lease is gone from every node's view: the quiet followers wake.
    cluster.addresses.lock().unwrap()[old] = None;
    cluster.wait("a new leader with no call", |c| {
        c.leader().is_some_and(|l| l != old)
    });
}

#[test]
fn the_member_driver_leaves_a_quiet_group_with_nothing_to_do_quiet() {
    let cluster = quiet_cluster("quiet-driver");
    let root = super::split::started(&cluster);
    super::split::retry("bootstrap", || root.bootstrap(GROUP).ok());
    let drivers = super::split::member_drivers(&cluster, 3);
    cluster.client().create("a", b"1").unwrap();
    cluster.wait("every replica quiet", all_quiet);
    // The drivers pass every 200 ms: none of them wakes the group, even
    // for a moment.
    for _ in 0..75 {
        assert!(all_quiet(&cluster), "a driver woke the group");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(drivers);
}

#[test]
fn the_splitter_leaves_a_quiet_group_that_did_not_grow_quiet() {
    use super::super::{NodeGroups, SplitSettings, Splitter};
    let cluster = quiet_cluster("quiet-splitter");
    let root = super::split::started(&cluster);
    super::split::retry("bootstrap", || root.bootstrap(GROUP).ok());
    let splitters: Vec<Splitter> = (0..3)
        .map(|i| {
            let peer = link(
                &cluster.addresses,
                &identity(&node_name(i), &format!("e{i}")),
            );
            Splitter::start(
                Arc::clone(&cluster.members[i].groups),
                oss_state::ranges::RangeStore::new(NodeGroups::new(
                    cluster.names.clone(),
                    peer,
                    ClientSettings::default(),
                )),
                SplitSettings {
                    enabled: true,
                    percent: 50,
                    check: Duration::from_millis(100),
                    cooldown: Duration::from_secs(600),
                    max_groups: 8,
                    write_rate: 0,
                },
            )
            .expect("splitter")
        })
        .collect();
    cluster.client().create("a", b"1").unwrap();
    // One look after the write, then none while nothing is applied.
    std::thread::sleep(Duration::from_millis(300));
    cluster.wait("every replica quiet", all_quiet);
    for _ in 0..50 {
        assert!(all_quiet(&cluster), "a splitter woke the group");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(splitters);
}

#[test]
fn a_quiet_group_whose_leader_is_stuck_elects_with_no_call_and_turns_calls_away() {
    let cluster = quiet_cluster("quiet-stuck");
    cluster.client().create("a", b"1").unwrap();
    cluster.wait("every replica quiet", all_quiet);
    let dogs: Vec<_> = cluster
        .members
        .iter()
        .map(|m| super::super::Watchdog::start(Arc::clone(&m.groups)).expect("watchdog"))
        .collect();
    let old = cluster.leader().unwrap();
    let service = cluster.members[old].slot.get().expect("service");
    // Its driver hangs in the next export, as on a disk that stopped
    // answering, while its node keeps its lease.
    service.hang();
    let exporting = Arc::clone(&service);
    let export = std::thread::spawn(move || exporting.export(Duration::from_secs(30)).is_ok());
    // The stuck replica still reports itself leader: look past it.
    cluster.wait("a new leader with no call", |c| {
        (0..3).any(|i| i != old && c.status(i).is_some_and(|s| s.leader))
    });
    assert!(service.stuck());
    let started = Instant::now();
    let refused = service.call(
        oss_state::wire::Request::Query(oss_state::Query::Get { key: "a".into() }),
        Duration::from_secs(5),
    );
    assert_eq!(refused, oss_state::Reply::NotLeader(None));
    assert!(started.elapsed() < Duration::from_millis(500));
    let mut buf = [0_u8; 8];
    assert_eq!(
        cluster.client().read("a", &mut buf).unwrap().map(|r| r.len),
        Some(1)
    );
    service.release();
    assert!(export.join().expect("export"));
    for d in &dogs {
        d.stop();
    }
}
