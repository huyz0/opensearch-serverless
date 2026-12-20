//! A node outside the configured ones joins a data group only when the pool
//! vouches for the sender and for the node itself, and catches up at most
//! two groups at once (ADR 0909 P3; docs/specs/ebs-state-role AC-52).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::state::StateStore;

use super::super::handlers::Joiner;
use super::super::pool::{Pool, parse};
use super::*;

// The root's answers: every group is in the map, and the pool is whatever
// the test set last.
struct Fake(Mutex<Option<Pool>>);

impl Roots for Fake {
    fn in_map(&self, _group: u64) -> Option<bool> {
        Some(true)
    }

    fn pending(&self, _parent: u64, _group: u64) -> Option<bool> {
        Some(false)
    }

    fn pool_recent(&self) -> Option<Option<Pool>> {
        Some(self.0.lock().expect("pool").clone())
    }
}

#[test]
fn a_pool_sender_brings_a_node_into_a_group_only_when_the_pool_names_both() {
    let mut cluster = Cluster::with_spares("pool-join", settings(), 2);
    cluster.start_joiner(4);
    let fake = Arc::new(Fake(Mutex::new(None)));
    let starter = Arc::clone(cluster.members[4].starter.as_ref().expect("starter"));
    starter.set_roots(Arc::clone(&fake) as _);
    let set = |text: &str| *fake.0.lock().expect("pool") = parse(text.as_bytes());
    let held = |g: u64| cluster.members[4].groups.get(g).is_some();
    let settle = || std::thread::sleep(Duration::from_millis(300));

    // No pool: a sender that is not configured is a stranger.
    starter.join(100, "n3");
    settle();
    assert!(!held(100));
    // The pool holds the sender but gives this node another id.
    set("replicas=1,3=n3,9=n4");
    starter.join(101, "n3");
    settle();
    assert!(!held(101));
    // The pool holds this node under its own id, not the sender.
    set("replicas=1,4=n4,5=n5");
    starter.join(102, "n3");
    settle();
    assert!(!held(102));
    // Both named: the group starts and talks to its sender.
    set("replicas=1,3=n3,4=n4");
    starter.join(103, "n3");
    super::split::retry("the vouched join", || held(103).then_some(()));
    let voters = |g: u64| {
        cluster.members[4]
            .groups
            .get(g)
            .and_then(|e| e.members)
            .map(|m| m.voters)
            .unwrap_or_default()
    };
    assert!(voters(103).contains(&(3, "n3".to_owned())));
    // A second group catching up is allowed, a third waits for one of them.
    starter.join(104, "n3");
    super::split::retry("the second join", || held(104).then_some(()));
    starter.join(105, "n3");
    settle();
    assert!(!held(105), "two groups are still catching up");
    starter.stop();
}

#[test]
fn a_pool_written_through_the_admin_moves_the_data_group_onto_its_nodes() {
    use super::split::{member_drivers, members_of, retry};
    let mut cluster = Cluster::with_spares("pool-move", settings(), 1);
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
    let (names, addresses) = (cluster.names.clone(), Arc::clone(&cluster.addresses));
    let client = || {
        super::super::NodeGroups::new(
            names.clone(),
            link(&addresses, &identity(&node_name(0), "e0")),
            ClientSettings {
                deadline: Duration::from_secs(20),
                attempt: Duration::from_secs(10),
                ..ClientSettings::default()
            },
        )
    };
    let groups = oss_state::ranges::RangeStore::new(client());
    retry("bootstrap", || groups.bootstrap(GROUP).ok());
    let store = cluster.client();
    for k in 0..20 {
        retry("a write", || store.create(&format!("k{k}"), b"v").ok());
    }
    // The new node runs the data group as a joiner; the root never names it.
    cluster.start_joiner(3);
    let admin = super::super::StateAdmin::new(client());
    let pool = b"replicas=3,1=n1,2=n2,3=n3";
    assert_eq!(
        admin.set_pool(b"replicas=2,1=n1,2=n2"),
        Err(super::super::AdminError::Invalid)
    );
    // Three replicas of one range on three nodes is 100% of a max of one.
    let small = super::super::StateAdmin::new(client()).with_max_groups(1);
    assert!(matches!(
        retry("a refusal", || match small.set_pool(pool) {
            Err(super::super::AdminError::Unavailable) => None,
            other => Some(other),
        }),
        Err(super::super::AdminError::Refused(_))
    ));
    // Group 1's bootstrap voters carry no name there: the configured list
    // still refuses a pool that swaps two of them.
    assert!(matches!(
        retry("a refusal", || {
            match admin.set_pool(b"replicas=3,1=n2,2=n1,3=n3") {
                Err(super::super::AdminError::Unavailable) => None,
                other => Some(other),
            }
        }),
        Err(super::super::AdminError::Refused(_))
    ));
    assert_eq!(admin.describe_pool(), Ok("{\"pool\":null}".to_owned()));
    retry("the pool", || admin.set_pool(pool).ok());
    let shown = admin.describe_pool().expect("describe");
    assert!(shown.contains("\"replicas\":3"), "{shown}");
    let drivers = member_drivers(&cluster, 3);
    // Node 0 leaves, node 3 takes its place, and the group never had fewer
    // than three voters.
    retry("the data group on its pool", || {
        let m = members_of(&cluster, GROUP)?;
        assert!(m.voters.len() >= 3, "{m:?}");
        (m.voters.iter().copied().collect::<Vec<_>>() == vec![1, 2, 3] && m.learners.is_empty())
            .then_some(())
    });
    for d in &drivers {
        d.stop();
    }
    // A client that knows the new node reads every key back.
    let mut all = cluster.names.clone();
    all.push((3, node_name(3)));
    let store = GroupClient::open(
        GROUP,
        all,
        link(&cluster.addresses, &identity("client", "ec")),
        ClientSettings {
            deadline: Duration::from_secs(20),
            attempt: Duration::from_secs(10),
            ..ClientSettings::default()
        },
    );
    for k in 0..20 {
        let got = retry("a read", || store.read(&format!("k{k}"), &mut [0; 8]).ok());
        assert!(got.is_some(), "k{k} lost");
    }
}
