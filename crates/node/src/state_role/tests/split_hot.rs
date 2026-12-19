//! A range split by write rate over the real transport: a range below its
//! byte share, written fast across its keys, is cut by its leader at its
//! median written key, not where its bytes fall in two; and a range whose
//! writes all go to one register still splits by its bytes
//! (docs/specs/metadata-on-state AC-42).

// ARITH: test deadlines from the clock; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use super::*;
use super::{retry, started};
use oss_state::command::{Query, Reply};
use oss_state::range::RangeState;
use oss_state::ranges::RangeStore;
use oss_state::wire::Request;

/// Starts a splitter on each node with `percent` and a write rate of 20.
fn splitters(cluster: &Cluster, percent: u64) -> Vec<super::super::super::Splitter> {
    use super::super::super::{NodeGroups, SplitSettings, Splitter};
    (0..3)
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
                    percent,
                    check: Duration::from_millis(200),
                    cooldown: Duration::from_secs(600),
                    max_groups: 8,
                    write_rate: 20,
                },
            )
            .expect("splitter")
        })
        .collect()
}

/// The child group node 0 runs, once there is one.
fn child(cluster: &Cluster) -> Option<u64> {
    cluster.members[0]
        .groups
        .ids()
        .into_iter()
        .find(|id| *id != 1 && *id != GROUP)
}

/// Where the parent range was cut: its end once the split committed, or
/// the pending cut before, asked of whichever replica leads it.
fn cut_of(cluster: &Cluster) -> String {
    retry("the parent's cut", || {
        cluster.members.iter().find_map(|m| {
            let entry = m.groups.get(GROUP)?;
            let service = entry.slot.get()?;
            match service.call(Request::Query(Query::Range), Duration::from_secs(2)) {
                Reply::Range(range) => {
                    let range: RangeState = *range;
                    range.end.or(range.pending.map(|p| p.at))
                }
                _ => None,
            }
        })
    })
}

/// Swaps every key of `keys` until node 0 runs a child, for at most 30 s.
fn write_until_split(
    store: &RangeStore<super::super::super::NodeGroups>,
    cluster: &Cluster,
    keys: &[String],
) -> u64 {
    let until = Instant::now() + Duration::from_secs(30);
    let mut round = 0u32;
    loop {
        if let Some(id) = child(cluster) {
            return id;
        }
        assert!(Instant::now() < until, "no split under write load");
        for k in keys {
            let mut buf = [0u8; 16];
            if let Ok(Some(read)) = store.read(k, &mut buf) {
                let _ = store.swap(k, read.generation, round.to_string().as_bytes());
            }
        }
        round = round.wrapping_add(1);
    }
}

#[test]
fn a_range_written_fast_is_split_by_its_leader_at_its_written_keys() {
    // 6 KB a group: the two cold registers fill a fifth, far from 90%.
    let cluster = Cluster::with_cap("hotsplit", settings(), 6_000);
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    let running = splitters(&cluster, 90);
    for k in ["a/0", "a/1"] {
        retry("a cold write", || store.create(k, &[7u8; 600]).ok());
    }
    let keys: Vec<String> = (0..20).map(|i| format!("t/{i:02}")).collect();
    for k in &keys {
        retry("a write", || store.create(k, b"0").ok());
    }
    let child = write_until_split(&store, &cluster, &keys);
    for m in &cluster.members {
        retry("the child on a node", || m.groups.get(child));
    }
    // The bytes would cut at `t/00`, the first key past the cold
    // directory; the writes cut in the middle of the hot keys.
    let _ = child;
    let start = cut_of(&cluster);
    assert!(
        start.as_str() >= "t/05" && start.as_str() <= "t/15",
        "cut at {start}"
    );
    let mut all_keys = vec!["a/0".to_owned(), "a/1".to_owned()];
    all_keys.extend(keys.iter().cloned());
    let all = retry("a listing", || {
        let mut got = Vec::new();
        // LIST: the in-memory groups, no object store.
        store
            .list("", None, 100, &mut |k, _| got.push(k.to_owned()))
            .ok()
            .map(|_| got)
            .filter(|g| g.len() == all_keys.len())
    });
    assert_eq!(all, all_keys);
    for s in &running {
        s.stop();
    }
}

#[test]
fn a_range_hot_at_one_register_still_splits_by_its_bytes() {
    let cluster = Cluster::with_cap("hotone", settings(), 6_000);
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    let running = splitters(&cluster, 50);
    let hot = vec!["z/hot".to_owned()];
    retry("the hot write", || store.create(&hot[0], b"0").ok());
    // Hot first, for several of the leader's looks; then past half the cap.
    let warm = Instant::now() + Duration::from_secs(2);
    while Instant::now() < warm {
        let mut buf = [0u8; 16];
        if let Ok(Some(read)) = store.read(&hot[0], &mut buf) {
            let _ = store.swap(&hot[0], read.generation, b"1");
        }
    }
    assert_eq!(child(&cluster), None, "one hot register gives no cut");
    for (i, dir) in ["a", "b", "c", "d"].iter().enumerate() {
        let key = format!("{dir}/{i}");
        retry("a cold write", || store.create(&key, &[7u8; 900]).ok());
    }
    write_until_split(&store, &cluster, &hot);
    let start = cut_of(&cluster);
    assert!(start.as_str() < "z/hot", "cut by bytes, at {start}");
    for s in &running {
        s.stop();
    }
}
