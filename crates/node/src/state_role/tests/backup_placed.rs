//! Backups of ranges placed on a pool (ADR 0909 P7; docs/specs/ebs-state-role
//! AC-54): the root's leader holds no data range, so each range's own leader
//! exports and uploads it; a round with no change makes no store request;
//! one changed range uploads only its own snapshot; a node that is not one
//! of group 1's voters cannot ask for an export.

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_state::backup::Manifest;
use oss_transport::actions::state::{BACKUP_ACTION, StateFrame};
use oss_transport::stream::Input;

use super::super::backup::{Exporter, Remote, Round, Runner, Target};
use super::placed::{Spread, spread};
use super::split::retry;
use super::*;

const PRINT: u64 = 0x5eed;

fn over(cluster: &Cluster, who: &str) -> super::super::NodeGroups {
    super::super::NodeGroups::new(
        cluster.names.clone(),
        link(&cluster.addresses, &identity(who, "ec")),
        ClientSettings::default(),
    )
}

fn requests(store: &Emulator) -> u64 {
    let m = store.meter();
    S3Op::ALL.iter().map(|op| m.count(*op)).sum()
}

// Runs every root voter's runner until one writes or finds nothing new.
fn round(runners: &mut [Runner]) -> Round {
    retry("a backup round on the root's leader", || {
        for r in runners.iter_mut() {
            match r.round() {
                Ok(Round::NotLeader) => {}
                Ok(Round::Retry(why)) | Err(why) => println!("backup round: {why}"),
                Ok(done) => return Some(done),
            }
        }
        None
    })
}

fn latest(store: &Arc<Emulator>) -> Manifest {
    let target = Target::new(Arc::clone(store) as Arc<dyn BlobStore>, "bk");
    let seq = target.latest().expect("latest");
    target.set(seq).expect("set").expect("named set")
}

#[test]
fn each_placed_range_is_exported_by_its_own_leader() {
    let Spread {
        cluster,
        ids,
        keys,
        drivers,
        ..
    } = spread("backup-placed");
    for d in &drivers {
        d.stop();
    }
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let target = || Target::new(Arc::clone(&store) as Arc<dyn BlobStore>, "bk");
    // Every node exports what it leads; the root voters run rounds.
    let mut exporters = Vec::new();
    for m in &cluster.members {
        let e = Exporter::start(Arc::clone(&m.groups), target(), PRINT, Duration::ZERO)
            .expect("exporter");
        *m.groups.exporter().write().expect("slot") = Some(Arc::clone(&e));
        exporters.push(e);
    }
    let mut runners: Vec<Runner> = (0..3)
        .map(|i| {
            Runner::new(
                Arc::clone(&cluster.members[i].groups),
                target(),
                2,
                Config::default().max_bytes,
            )
            .with_remote(Remote::new(Arc::new(over(&cluster, &node_name(i))), PRINT))
        })
        .collect();
    let Round::Written(first) = round(&mut runners) else {
        panic!("no set written");
    };
    // The root's leader leads at most two of the three ranges: at least one
    // came from another node.
    let leads = |n: usize, g: u64| {
        cluster.members[n]
            .groups
            .get(g)
            .and_then(|e| e.slot.get())
            .is_some_and(|s| s.status().leader)
    };
    let root = (0..3).find(|n| leads(*n, 1)).expect("a root leader");
    assert!(
        ids.iter().any(|g| !leads(root, *g)),
        "the root leads every range"
    );
    let set = latest(&store);
    assert_eq!(set.seq, first);
    let named: Vec<u64> = set.groups.iter().map(|e| e.group).collect();
    let mut want = vec![1, ids[0], ids[1], ids[2]];
    want.sort_unstable();
    assert_eq!(named, want);
    // Nothing changed: one call to each range's leader, no store request.
    let before = requests(&store);
    assert_eq!(round(&mut runners), Round::Unchanged);
    assert_eq!(requests(&store), before);
    // One key in the first range: its snapshot, the set and the pointer.
    let groups = over(&cluster, &node_name(0));
    let ranges = oss_state::ranges::RangeStore::new(groups);
    retry("a write", || ranges.create("a/new", b"v").ok());
    let puts = store.meter().count(S3Op::Put);
    let Round::Written(second) = round(&mut runners) else {
        panic!("no second set");
    };
    assert_eq!(second, first.saturating_add(1));
    // The range's snapshot, the set and the pointer; a round tried again
    // may create the same snapshot key once more.
    let more = store.meter().count(S3Op::Put).saturating_sub(puts);
    assert!((3..=5).contains(&more), "{more} PUTs");
    let next = latest(&store);
    let changed: Vec<u64> = next
        .groups
        .iter()
        .filter(|e| !set.groups.contains(e))
        .map(|e| e.group)
        .collect();
    assert_eq!(changed, vec![ids[0]], "{keys:?}");
    // A node outside group 1 cannot make a node export.
    let ask = super::super::backup::wire_ask(ids[0], PRINT);
    let stranger = link(&cluster.addresses, &identity(&node_name(4), "e4"));
    let frame = StateFrame {
        group: ids[0],
        body: ask,
        ..StateFrame::default()
    };
    for n in 0..6 {
        let got = stranger.call(&node_name(n), BACKUP_ACTION, &frame, Duration::from_secs(5));
        let answered = got
            .ok()
            .and_then(|b| StateFrame::read(&mut Input::new(&b)).ok())
            .is_some();
        assert!(!answered, "node {n} answered a stranger");
    }
    // The same ask from a root voter is answered by the range's leader.
    let leader = (0..6).find(|n| leads(*n, ids[0])).expect("a range leader");
    let voter = link(&cluster.addresses, &identity(&node_name(0), "e0"));
    let got = voter
        .call(
            &node_name(leader),
            BACKUP_ACTION,
            &frame,
            Duration::from_secs(5),
        )
        .expect("a voter is answered");
    assert!(StateFrame::read(&mut Input::new(&got)).is_ok());
    // A root voter asking for another target, or a node not holding the
    // group, is told so.
    let answer = |body: Vec<u8>, n: usize| {
        let frame = StateFrame {
            group: ids[0],
            body,
            ..StateFrame::default()
        };
        let bytes = voter
            .call(&node_name(n), BACKUP_ACTION, &frame, Duration::from_secs(5))
            .expect("an answer");
        StateFrame::read(&mut Input::new(&bytes))
            .expect("a frame")
            .body
    };
    let other = answer(super::super::backup::wire_ask(ids[0], PRINT + 1), 1);
    assert_eq!(other.get(1), Some(&8), "other target");
    // Node 0 left every range: it does not lead the first one.
    let away = answer(super::super::backup::wire_ask(ids[0], PRINT), 0);
    assert!(matches!(away.get(1), Some(1 | 2)), "{away:?}");
    for e in &exporters {
        e.stop();
    }
}

// docs/specs/ebs-state-role AC-49: before any range is mapped, the first
// range serves every key, and the root's leader does not hold it: the set
// still names it, exported by its own leader, or a restore from the set
// would come back without it.
#[test]
fn with_no_map_yet_the_first_range_is_exported_by_its_own_leader() {
    let mut cluster = Cluster::with_spares("backup-first", settings(), 1);
    cluster.wait("a leader", |c| c.leader().is_some());
    let client = cluster.client();
    retry("a write", || client.create("k", b"v").ok());
    // Group 1 on the spare alone: it leads the root and holds no range.
    cluster.start_joiner(3);
    cluster.members[3]
        .starter
        .as_ref()
        .expect("starter")
        .start(
            1,
            &[3],
            Some(&oss_state::Kv::new(Config::default().max_bytes)),
        )
        .expect("root");
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let target = || Target::new(Arc::clone(&store) as Arc<dyn BlobStore>, "bk");
    let mut exporters = Vec::new();
    for m in &cluster.members {
        let e = Exporter::start(Arc::clone(&m.groups), target(), PRINT, Duration::ZERO)
            .expect("exporter");
        *m.groups.exporter().write().expect("slot") = Some(Arc::clone(&e));
        exporters.push(e);
    }
    // The asks are signed as a root voter the ranges' nodes know.
    let mut runner = vec![
        Runner::new(
            Arc::clone(&cluster.members[3].groups),
            target(),
            2,
            Config::default().max_bytes,
        )
        .with_remote(Remote::new(Arc::new(over(&cluster, &node_name(0))), PRINT)),
    ];
    assert_eq!(round(&mut runner), Round::Written(1));
    let named: Vec<u64> = latest(&store).groups.iter().map(|e| e.group).collect();
    assert_eq!(named, vec![1, GROUP]);
    // Nothing changed: one call to the range's leader, no store request.
    let before = requests(&store);
    assert_eq!(round(&mut runner), Round::Unchanged);
    assert_eq!(requests(&store), before);
    for e in &exporters {
        e.stop();
    }
}
