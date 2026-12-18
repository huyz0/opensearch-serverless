//! Ranges placed on a pool of five of six nodes over the real transport (ADR 0909
//! P3, P4; docs/specs/ebs-state-role AC-53): three ranges move onto their
//! targets so no node holds them all, a client on a node outside the pool
//! finds each of them, a pool change moves them again, and a leader that
//! dies right after a move is replaced, with no key lost.

use std::collections::BTreeSet;

use oss_blob::state::StateStore;
use oss_state::command::{Query, Reply};
use oss_state::members::Members;
use oss_state::ranges::{Groups, RangeStore, SplitOutcome};
use oss_state::wire::Request;

use super::super::NodeGroups;
use super::super::pool::{Pool, parse, target};
use super::split::{member_drivers, retry};
use super::*;

// Ids above 0 only: id 0 names no replica, so node 0 leaves every range.
const FIVE: &[u8] = b"replicas=3,1=n1,2=n2,3=n3,4=n4,5=n5";
const FOUR: &[u8] = b"replicas=3,1=n1,2=n2,3=n3,4=n4";

fn client(cluster: &Cluster, who: &str) -> NodeGroups {
    NodeGroups::new(
        cluster.names.clone(),
        link(&cluster.addresses, &identity(who, "ec")),
        ClientSettings {
            deadline: Duration::from_secs(20),
            attempt: Duration::from_secs(5),
            ..ClientSettings::default()
        },
    )
}

fn members_of(groups: &NodeGroups, group: u64) -> Option<Members> {
    match groups.exchange(group, &Request::Query(Query::Members)) {
        Some(Reply::Members(bytes)) => Members::decode(bytes.get(1..)?),
        _ => None,
    }
}

// The root map's keys with each register's generation.
fn map_of(groups: &NodeGroups) -> Vec<(String, u64)> {
    retry("the root map", || {
        // LIST: the root map of the in-memory group, no object store.
        let ask = Request::Query(Query::List {
            prefix: "ranges/".into(),
            start_after: None,
            max: 100,
        });
        let Some(Reply::Page { keys, .. }) = groups.exchange(1, &ask) else {
            return None;
        };
        keys.into_iter()
            .map(|(k, _)| {
                let get = Request::Query(Query::Get { key: k.clone() });
                match groups.exchange(1, &get) {
                    Some(Reply::Value(Some((generation, _)))) => Some((k, generation)),
                    _ => None,
                }
            })
            .collect()
    })
}

// Waits until every group's voters are its target in `pool` (the ids it or
// group 1 removed left out) with no learner.
fn placed(groups: &NodeGroups, pool: &Pool, ids: &[u64]) -> Vec<BTreeSet<NodeId>> {
    ids.iter()
        .map(|g| {
            retry("a group on its target", || {
                let m = members_of(groups, *g)?;
                let want: BTreeSet<NodeId> = target(pool, *g, &m.removed).into_iter().collect();
                let got: BTreeSet<NodeId> = m.voters.iter().copied().collect();
                (got == want && m.learners.is_empty()).then_some(got)
            })
        })
        .collect()
}

// Two child ids whose three targets share no node and use both new nodes.
fn spread_children(pool: &Pool) -> (u64, u64) {
    let none = BTreeSet::new();
    let t = |g: u64| -> BTreeSet<NodeId> { target(pool, g, &none).into_iter().collect() };
    for a in 1..400_u64 {
        for b in a.saturating_add(1)..400 {
            let (c1, c2) = ((GROUP << 32) | a, (GROUP << 32) | b);
            let sets = [t(GROUP), t(c1), t(c2)];
            let common = sets[0]
                .iter()
                .filter(|n| sets[1].contains(n) && sets[2].contains(n));
            let used: BTreeSet<NodeId> = sets.iter().flatten().copied().collect();
            if common.count() == 0 && used.contains(&3) && used.contains(&4) {
                return (c1, c2);
            }
        }
    }
    panic!("no spread");
}

// Six nodes: group 1 and three ranges on nodes 0 to 2, then the pool
// `FIVE` written and the ranges placed on it, so no node holds them all.
pub(super) struct Spread {
    pub(super) cluster: Cluster,
    pub(super) ids: [u64; 3],
    pub(super) keys: Vec<String>,
    pub(super) drivers: Vec<super::super::MemberDriver>,
    map: Vec<(String, u64)>,
}

pub(super) fn spread(tag: &str) -> Spread {
    let mut cluster = Cluster::with_spares(tag, settings(), 3);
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
    let store = RangeStore::new(client(&cluster, &node_name(0)));
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    let five = parse(FIVE).expect("pool");
    let (c1, c2) = spread_children(&five);
    let keys: Vec<String> = ('a'..='z').map(|c| format!("{c}/k")).collect();
    for k in &keys {
        retry("a write", || store.create(k, b"v").ok());
    }
    retry("begin", || {
        store.begin_split(GROUP, "h", c1, vec![0, 1, 2]).ok()
    });
    retry("finish", || {
        matches!(store.finish_split(GROUP), Ok(SplitOutcome::Committed)).then_some(())
    });
    retry("begin", || {
        store.begin_split(c1, "p", c2, vec![0, 1, 2]).ok()
    });
    retry("finish", || {
        matches!(store.finish_split(c1), Ok(SplitOutcome::Committed)).then_some(())
    });
    // Two more nodes, never in group 1, and the pool written through the
    // admin.
    for i in 3..6 {
        cluster.start_joiner(i);
    }
    let reader = client(&cluster, &node_name(0));
    let map = map_of(&reader);
    assert_eq!(map.len(), 3);
    let admin = super::super::StateAdmin::new(client(&cluster, &node_name(0)));
    retry("the pool", || admin.set_pool(FIVE).ok());
    let drivers = member_drivers(&cluster, 6);
    let ids = [GROUP, c1, c2];
    let homes = placed(&reader, &five, &ids);
    assert!(
        (0..6).all(|n| homes.iter().any(|h| !h.contains(&n))),
        "a node holds every range: {homes:?}"
    );
    Spread {
        cluster,
        ids,
        keys,
        drivers,
        map,
    }
}

#[test]
fn ranges_spread_over_a_pool_of_five_and_a_client_outside_it_finds_every_key() {
    let Spread {
        mut cluster,
        ids,
        keys,
        drivers,
        map,
    } = spread("placed");
    let reader = client(&cluster, &node_name(0));
    let admin = super::super::StateAdmin::new(client(&cluster, &node_name(0)));
    // A client on a node outside the pool and group 1 reads every key.
    let outside = RangeStore::new(client(&cluster, "client"));
    let read_all = |s: &RangeStore<NodeGroups>| {
        for k in &keys {
            let got = retry("a read", || s.read(k, &mut [0; 8]).ok().flatten());
            assert_eq!(got.len, 1, "{k}");
        }
    };
    read_all(&outside);
    assert_eq!(map_of(&reader), map, "nothing was written to the root map");
    // The pool loses node 5: groups move off it.
    retry("the smaller pool", || admin.set_pool(FOUR).ok());
    let four = parse(FOUR).expect("pool");
    let homes = placed(&reader, &four, &ids);
    assert!(
        homes.iter().all(|h| !h.contains(&5) && !h.contains(&0)),
        "{homes:?}"
    );
    read_all(&outside);
    // The leader of a range that moved onto node 3 dies at once.
    let moved = *ids
        .iter()
        .zip(&homes)
        .find(|(_, h)| h.contains(&3))
        .expect("a range on node 3")
        .0;
    let leader = retry("the leader", || {
        (0..6).find(|i| {
            cluster.members[*i]
                .groups
                .get(moved)
                .and_then(|e| e.slot.get())
                .is_some_and(|s| s.status().leader)
        })
    });
    for d in &drivers {
        d.stop();
    }
    cluster.stop(leader);
    // A key in that range: `a` below `h`, `h` up to `p`, `p` on.
    let key = match moved {
        g if g == GROUP => "a/after",
        g if g == ids[1] => "h/after",
        _ => "p/after",
    };
    retry("a write after the leader died", || {
        outside.create(key, b"v").ok()
    });
    read_all(&outside);
}
