//! Voters on a node gone from the fleet view are replaced (ADR 0909 P8;
//! docs/specs/ebs-state-role AC-55): ranges placed on a pool of five, one
//! pool node that holds ranges stops and leaves the fleet view, and past
//! the grace every range it held is back to three voters on live nodes,
//! with group 1 untouched (it keeps the lost node when it was a voter) and
//! no key lost.

use std::collections::BTreeSet;

use oss_blob::state::StateStore;
use oss_state::command::{Query, Reply};
use oss_state::members::Members;
use oss_state::ranges::{Groups, RangeStore};
use oss_state::wire::Request;

use super::placed::{Spread, spread};
use super::split::{member_drivers_with, retry};
use super::*;
use crate::state_role::settings::Replace;

fn members(groups: &super::super::NodeGroups, group: u64) -> Option<Members> {
    match groups.exchange(group, &Request::Query(Query::Members)) {
        Some(Reply::Members(bytes)) => Members::decode(bytes.get(1..)?),
        _ => None,
    }
}

#[test]
fn a_ranges_voter_on_a_node_gone_past_the_grace_is_replaced() {
    let Spread {
        mut cluster,
        ids,
        keys,
        drivers,
        ..
    } = spread("replace");
    for d in &drivers {
        d.stop();
    }
    let (names, addresses) = (cluster.names.clone(), Arc::clone(&cluster.addresses));
    let client = || {
        super::super::NodeGroups::new(
            names.clone(),
            link(&addresses, &identity("client", "ec")),
            ClientSettings {
                deadline: Duration::from_secs(20),
                attempt: Duration::from_secs(5),
                ..ClientSettings::default()
            },
        )
    };
    let reader = client();
    let root_before = retry("group 1", || members(&reader, 1));
    // A pool node holding a range, a voter of group 1 first: group 1 must
    // keep it while the ranges replace it.
    let homes: Vec<BTreeSet<NodeId>> = ids
        .iter()
        .map(|g| retry("a range's voters", || members(&reader, *g)).voters)
        .collect();
    let lost = (1..6)
        .find(|n| homes.iter().any(|h| h.contains(&(*n as NodeId))))
        .expect("a pool node holding a range");
    cluster.stop(lost);
    cluster.addresses.lock().unwrap()[lost] = None;
    let fast = Replace {
        after: Some(Duration::from_secs(1)),
        max_absent: 3,
    };
    let live: Vec<usize> = (0..6).filter(|n| *n != lost).collect();
    let drivers: Vec<_> = member_drivers_with(&cluster, 6, None, fast)
        .into_iter()
        .enumerate()
        .filter(|(i, _)| live.contains(i))
        .map(|(_, d)| d)
        .collect();
    for g in &ids {
        retry("the range off the lost node", || {
            let m = members(&reader, *g)?;
            (m.voters.len() == 3 && m.learners.is_empty() && !m.voters.contains(&(lost as NodeId)))
                .then_some(())
        });
    }
    let root_after = retry("group 1", || members(&reader, 1));
    assert_eq!(
        root_before.voters, root_after.voters,
        "group 1 is the operator's"
    );
    let store = RangeStore::new(client());
    for k in &keys {
        let got = retry("a read", || store.read(k, &mut [0; 8]).ok().flatten());
        assert_eq!(got.len, 1, "{k}");
    }
    for d in &drivers {
        d.stop();
    }
}
