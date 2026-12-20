//! Backups of a three-node state role on the in-process S3 emulator
//! (docs/specs/ebs-state-role AC-49, AC-50): only the root's leader writes
//! a set, a round with no change makes no request, a split in progress is
//! never backed up, old sets are pruned, and a set restores into empty
//! directories that serve its registers.

use super::split::{retry, started};
use super::*;
use crate::state_role::backup::{Round, Runner, Target};
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_state::backup::Manifest;

fn target(store: &Arc<Emulator>) -> Target {
    Target::new(Arc::clone(store) as Arc<dyn BlobStore>, "bk")
}

// A runner on every node; the one round that writes is the leader's.
fn runners(cluster: &Cluster, store: &Arc<Emulator>, keep: usize) -> Vec<Runner> {
    cluster
        .members
        .iter()
        .map(|m| {
            Runner::new(
                Arc::clone(&m.groups),
                target(store),
                keep,
                Config::default().max_bytes,
            )
        })
        .collect()
}

// Waits until every replica of every group has applied what its leader
// has, and the counts held still for a moment (a status is published after
// its batch, so one look can see a leader before it applied): a backup is
// taken from the root leader's own replicas.
fn settle(cluster: &Cluster) {
    let mut last = Vec::new();
    retry("replicas caught up", || {
        let ids = cluster.members[0].groups.ids();
        let now: Vec<Vec<u64>> = ids
            .iter()
            .map(|g| {
                cluster
                    .members
                    .iter()
                    .filter_map(|m| m.groups.get(*g)?.slot.get())
                    .map(|s| s.status().applied)
                    .collect()
            })
            .collect();
        let even = now
            .iter()
            .all(|a: &Vec<u64>| a.len() == cluster.members.len() && a.iter().all(|x| *x == a[0]));
        let held = even && now == last;
        last = now;
        std::thread::sleep(Duration::from_millis(100));
        held.then_some(())
    });
}

// Runs every runner until one writes or says nothing changed.
fn round(runners: &mut [Runner]) -> Round {
    retry("a backup round on the root's leader", || {
        for r in runners.iter_mut() {
            match r.round() {
                Ok(Round::NotLeader) | Ok(Round::Retry(_)) | Err(_) => {}
                Ok(done) => return Some(done),
            }
        }
        None
    })
}

fn writes(store: &Emulator) -> u64 {
    let m = store.meter();
    m.count(S3Op::Put).saturating_add(m.count(S3Op::Delete))
}

#[test]
fn the_roots_leader_backs_up_what_changed_and_an_idle_round_makes_no_request() {
    let cluster = Cluster::new("backup", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    for k in ["a", "b", "c"] {
        retry("a write", || store.create(k, k.as_bytes()).ok());
    }
    let s3 = Arc::new(Emulator::new(1 << 30, 7));
    settle(&cluster);
    let mut all = runners(&cluster, &s3, 2);
    assert_eq!(round(&mut all), Round::Written(1));
    let first = target(&s3).set(1).unwrap().unwrap();
    assert_eq!(
        first.groups.iter().map(|e| e.group).collect::<Vec<_>>(),
        [1, GROUP]
    );
    assert_eq!(target(&s3).latest().unwrap(), 1);
    // Nothing changed: no new set and no request at all.
    let before = s3.meter().total();
    assert_eq!(round(&mut all), Round::Unchanged);
    assert_eq!(s3.meter().total(), before);
    // One group changed: one snapshot, the set and the pointer.
    retry("a write", || store.create("d", b"d").ok());
    settle(&cluster);
    let before = writes(&s3);
    assert_eq!(round(&mut all), Round::Written(2));
    assert_eq!(
        writes(&s3) - before,
        3,
        "one snapshot, one set, the pointer"
    );
    let second = target(&s3).set(2).unwrap().unwrap();
    assert_eq!(second.groups[0], first.groups[0], "the root is reused");
    // A third set: the first is pruned with the snapshot only it named.
    retry("a write", || store.create("e", b"e").ok());
    settle(&cluster);
    assert_eq!(round(&mut all), Round::Written(3));
    assert_eq!(target(&s3).set(1).unwrap(), None);
    let mut buf = [0u8; 16];
    let mut sink = |_: &[u8]| Ok(());
    let gone = s3.get(
        &format!("bk/{}", first.groups[1].key),
        oss_blob::ByteRange::Full,
        &mut buf,
        &mut sink,
    );
    assert!(
        matches!(gone, Err(oss_blob::BlobError::NotFound)),
        "{gone:?}"
    );
    let root_kept = s3.head(&format!("bk/{}", first.groups[0].key)).unwrap();
    assert!(root_kept.is_some(), "the root snapshot is still named");
    // A fresh runner (a new leader) learns the sets from the store.
    let mut fresh = runners(&cluster, &s3, 2);
    retry("a write", || store.create("f", b"f").ok());
    settle(&cluster);
    assert_eq!(round(&mut fresh), Round::Written(4));
    // A runner that stopped between its set and the pointer left the
    // pointer behind: the next one finds the sets past it.
    let mut buf = vec![0u8; 64];
    s3.put(
        "bk/latest",
        &mut oss_blob::SliceSource::new(b"2\n"),
        &mut buf,
    )
    .unwrap();
    let mut after = runners(&cluster, &s3, 2);
    retry("a write", || store.create("g", b"g").ok());
    settle(&cluster);
    assert_eq!(round(&mut after), Round::Written(5));
}

#[test]
fn a_split_in_progress_is_never_backed_up() {
    let cluster = Cluster::new("backup-split", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    for k in ["a", "m", "z"] {
        retry("a write", || store.create(k, k.as_bytes()).ok());
    }
    retry("begin", || {
        store
            .begin_split(GROUP, "m", (GROUP << 32) | 9, vec![0, 1, 2])
            .ok()
    });
    let s3 = Arc::new(Emulator::new(1 << 30, 7));
    settle(&cluster);
    let mut all = runners(&cluster, &s3, 2);
    let saw = retry("the root's leader runs", || {
        all.iter_mut().find_map(|r| match r.round() {
            Ok(Round::NotLeader) | Err(_) => None,
            Ok(other) => Some(other),
        })
    });
    assert!(
        matches!(saw, Round::Retry(ref why) if why.contains("Splitting")),
        "{saw:?}"
    );
    assert_eq!(target(&s3).latest().unwrap(), 0);
}

#[test]
fn a_set_restores_into_empty_directories_that_serve_its_registers() {
    let cluster = Cluster::new("backup-restore", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    retry("a write", || store.create("k", b"v").ok());
    let s3 = Arc::new(Emulator::new(1 << 30, 7));
    settle(&cluster);
    let mut all = runners(&cluster, &s3, 2);
    assert_eq!(round(&mut all), Round::Written(1));
    let set: Manifest = target(&s3).set(1).unwrap().unwrap();
    let dir = std::env::temp_dir().join(format!("oss-state-restore-{}", std::process::id()));
    let state = dir.join("state");
    // Leftovers of a boot that never finished are cleared first.
    std::fs::create_dir_all(ChildStarter::dir_of(&state, 99)).unwrap();
    let done = crate::state_role::restore(&target(&s3), 1, &state, 5, &[5], 1 << 30).unwrap();
    assert_eq!(done.groups, [1, GROUP]);
    assert!(crate::state_role::restored_marker(&state).exists());
    assert!(!ChildStarter::dir_of(&state, 99).exists());
    assert!(crate::state_role::marker_of(&ChildStarter::dir_of(&state, GROUP)).exists());
    for (group, place) in [
        (1, state.clone()),
        (GROUP, ChildStarter::dir_of(&state, GROUP)),
    ] {
        let disk = FsDisk::open(&place).unwrap();
        let host = Host::open(5, vec![5], Config::default(), Settings::default(), disk).unwrap();
        let entry = set.groups.iter().find(|e| e.group == group).unwrap();
        assert_eq!(host.raft().snapshot_index(), entry.index + (1 << 32));
        if group == GROUP {
            let (generation, value) = host
                .raft()
                .kv()
                .iter()
                .find(|(k, _, _)| *k == "k")
                .map(|(_, g, v)| (g, v.to_vec()))
                .unwrap();
            assert_eq!(value, b"v");
            assert!(generation > 1 << 40);
        }
    }
    // A damaged copy is refused, never seeded.
    let key = format!("bk/{}", set.groups[1].key);
    let mut bytes = Vec::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut sink = |c: &[u8]| {
        bytes.extend_from_slice(c);
        Ok(())
    };
    s3.get(&key, oss_blob::ByteRange::Full, &mut buf, &mut sink)
        .unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    s3.put(&key, &mut oss_blob::SliceSource::new(&bytes), &mut buf)
        .unwrap();
    let err = crate::state_role::restore(&target(&s3), 1, &state, 5, &[5], 1 << 30).unwrap_err();
    assert!(err.contains("CRC"), "{err}");
    // A set that is not there.
    assert!(crate::state_role::restore(&target(&s3), 9, &state, 5, &[5], 1 << 30).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

// A set whose groups do not tile the key space its root names is refused
// before anything is seeded; a restore that stopped after one group was
// seeded is cleared and done again; a directory a running replica holds is
// never cleared.
#[test]
fn a_restore_refuses_a_set_with_a_gap_and_redoes_one_that_never_finished() {
    let cluster = Cluster::new("backup-redo", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    retry("a write", || store.create("k", b"v").ok());
    let s3 = Arc::new(Emulator::new(1 << 30, 7));
    settle(&cluster);
    let mut all = runners(&cluster, &s3, 4);
    assert_eq!(round(&mut all), Round::Written(1));
    let whole: Manifest = target(&s3).set(1).unwrap().unwrap();
    // Set 2 names the root alone, whose map still names the data group.
    let gap = Manifest {
        seq: 2,
        groups: whole
            .groups
            .iter()
            .filter(|e| e.group == 1)
            .cloned()
            .collect(),
    };
    let mut buf = vec![0u8; 1 << 16];
    s3.put(
        &format!("bk/{}", oss_state::backup::set_key(2)),
        &mut oss_blob::SliceSource::new(&gap.encode()),
        &mut buf,
    )
    .unwrap();
    let dir = std::env::temp_dir().join(format!("oss-state-redo-{}", std::process::id()));
    let state = dir.join("state");
    let err = crate::state_role::restore(&target(&s3), 2, &state, 5, &[5], 1 << 30).unwrap_err();
    assert!(err.contains("does not tile"), "{err}");
    assert!(!state.join("identity").exists(), "nothing seeded");
    assert!(!crate::state_role::restored_marker(&state).exists());
    // A restore that stopped after the root was seeded: no child, no
    // marker. The next one clears it and seeds every group.
    crate::state_role::restore(&target(&s3), 1, &state, 5, &[5], 1 << 30).unwrap();
    let child = ChildStarter::dir_of(&state, GROUP);
    std::fs::remove_dir_all(&child).unwrap();
    std::fs::remove_file(crate::state_role::marker_of(&child)).unwrap();
    std::fs::remove_file(crate::state_role::restored_marker(&state)).unwrap();
    std::fs::create_dir_all(dir.join("state.restore")).unwrap();
    std::fs::write(dir.join("state.restore").join("g9"), b"partial").unwrap();
    let done = crate::state_role::restore(&target(&s3), 1, &state, 5, &[5], 1 << 30).unwrap();
    assert_eq!(done.groups, [1, GROUP]);
    assert!(!dir.join("state.restore").exists());
    assert!(crate::state_role::restored_marker(&state).exists());
    let disk = FsDisk::open(&child).unwrap();
    let host = Host::open(5, vec![5], Config::default(), Settings::default(), disk).unwrap();
    assert!(
        host.raft()
            .kv()
            .iter()
            .any(|(k, _, v)| k == "k" && v == b"v")
    );
    drop(host);
    // A replica holding the root directory: refused, and left as it was.
    let held = FsDisk::open(&state).unwrap();
    std::fs::remove_file(crate::state_role::restored_marker(&state)).unwrap();
    let err = crate::state_role::restore(&target(&s3), 1, &state, 5, &[5], 1 << 30).unwrap_err();
    assert!(err.contains(&state.display().to_string()), "{err}");
    assert!(
        state.join("identity").exists(),
        "not cleared under a replica"
    );
    assert!(child.join("identity").exists());
    drop(held);
    let _ = std::fs::remove_dir_all(&dir);
}
