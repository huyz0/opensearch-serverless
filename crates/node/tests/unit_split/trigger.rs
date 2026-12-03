//! docs/specs/unit-split-trigger AC-1 to AC-3: a unit splits on its own once
//! its published bytes pass the size its index, else the cluster, names,
//! and only while splits are on.

use std::sync::atomic::Ordering;
use std::time::Duration;

use oss_blob::S3Op;

use super::suite_rig::{Cluster, wait_for};

use super::{
    Writes, assert_all_once, bulk, bulk_same, create, layout_of, put_settings, shared_store,
};

/// A node that reads the cluster register every 100 ms.
fn one_node() -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.set("OSS_CLUSTER_SETTINGS_POLL_MS", "100");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    cluster
}

/// Creates an adaptive index that splits past `bytes`.
fn create_sized(cluster: &Cluster, index: &str, bytes: u64) {
    let made = cluster.call(
        0,
        "PUT",
        &format!("/{index}"),
        Some(&format!(
            r#"{{"settings":{{"index.serverless.shard_mode":"adaptive","index.serverless.split.max_unit_bytes":"{bytes}"}}}}"#
        )),
    );
    assert_eq!(made.status, 200, "{}", made.text());
}

/// The bytes unit 0 of `index` has published: its manifest's lengths.
fn published(store: &std::sync::Arc<dyn oss_blob::BlobStore>, index: &str) -> u64 {
    let descriptors = oss_meta::DescriptorStore::new(
        std::sync::Arc::clone(store),
        "",
        oss_meta::DeleteMode::Tombstone,
    )
    .expect("descriptors");
    let mut buf = vec![0u8; 1 << 20];
    let uuid = descriptors
        .get(index, &mut buf)
        .expect("reads")
        .expect("an index")
        .uuid
        .into_owned();
    let mut commit = vec![0u8; 1 << 20];
    descriptors
        .commit_bytes(index, &uuid, None, 0, &mut commit)
        .expect("reads")
        .expect("lengths recorded")
}

/// Waits until two reads of `index`'s layout a second apart agree, with
/// nothing pending, and gives it.
fn settled(store: &std::sync::Arc<dyn oss_blob::BlobStore>, index: &str) -> super::UnitLayout {
    let mut last = layout_of(store, index);
    for _ in 0..60 {
        std::thread::sleep(Duration::from_secs(1));
        let now = layout_of(store, index);
        if now == last && now.pending().is_none() {
            return now;
        }
        last = now;
    }
    panic!("the layout of {index} never settled: {last:?}");
}

fn refresh(cluster: &Cluster, index: &str) {
    let r = cluster.call(0, "POST", &format!("/{index}/_refresh"), None);
    assert_eq!(r.status, 200, "{}", r.text());
}

#[test]
fn a_unit_past_its_size_splits_on_its_own_and_an_index_under_its_own_size_does_not() {
    let cluster = one_node();
    create(&cluster, 0, "grows");
    // Past the cluster's size, but under its own.
    create_sized(&cluster, "kept", 1 << 30);
    put_settings(
        &cluster,
        0,
        r#"{"serverless.split.enabled":"true","serverless.split.max_unit_bytes":"4096"}"#,
    );
    // Past the node's next read of the register.
    std::thread::sleep(Duration::from_millis(500));
    // `kept` publishes past the cluster's size first, while no split runs.
    for n in 0..4 {
        assert!(
            bulk(&cluster, 0, "kept", n * 100..n * 100 + 100),
            "the other index"
        );
        refresh(&cluster, "kept");
    }
    assert!(bulk(&cluster, 0, "grows", 0..200), "the first writes");
    let store = shared_store(&cluster);
    let writes = Writes::new();
    std::thread::scope(|s| {
        s.spawn(|| writes.run(&cluster, 0, "grows", 1_000));
        // A refresh publishes: the publish finds unit 0 past its size.
        wait_for("unit 0 retires with no call to split it", 60, || {
            refresh(&cluster, "grows");
            layout_of(&store, "grows").units().iter().all(|u| u.id != 0)
        });
        let at = writes.acked().len();
        wait_for("writes after the split", 30, || {
            writes.acked().len() >= at + 30
        });
        writes.stop.store(true, Ordering::Relaxed);
    });
    // No split starts after this, and one running ends.
    put_settings(&cluster, 0, r#"{"serverless.split.enabled":"false"}"#);
    let layout = settled(&store, "grows");
    let refused = writes.refused.lock().expect("refused").clone();
    assert!(refused.is_empty(), "bulks from {refused:?} were refused");
    assert!(layout.units().len() >= 2, "{layout:?}");
    let mut acked: Vec<u32> = (0..200).collect();
    acked.extend(writes.acked());
    refresh(&cluster, "grows");
    let live = layout.units().len();
    wait_for("the search plans from the split layout", 30, || {
        let count = cluster.call(0, "GET", "/grows/_count", None).text();
        count.contains(&format!("\"total\":{live}"))
            && count.contains(&format!("\"count\":{}", acked.len()))
    });
    assert_all_once(&cluster, 0, "grows", &layout, &acked);
    // Past the cluster's size well before `grows` split, and still whole.
    let bytes = published(&store, "kept");
    assert!(bytes > 4096, "kept published {bytes} bytes");
    let kept = layout_of(&store, "kept");
    assert_eq!(kept.units().len(), 1, "under its own size: {kept:?}");
    assert!(kept.pending().is_none());
}

#[test]
fn with_splits_off_a_unit_past_its_size_stays_whole() {
    let cluster = one_node();
    create_sized(&cluster, "grows", 1 << 10);
    put_settings(&cluster, 0, r#"{"serverless.split.max_unit_bytes":"1024"}"#);
    for n in 0..4 {
        assert!(bulk(&cluster, 0, "grows", n * 100..n * 100 + 100), "writes");
        refresh(&cluster, "grows");
    }
    // Past the node's next read of the register, and a publish after it.
    std::thread::sleep(Duration::from_millis(500));
    refresh(&cluster, "grows");
    std::thread::sleep(Duration::from_millis(500));
    let layout = layout_of(&shared_store(&cluster), "grows");
    assert_eq!(layout.units().len(), 1, "{layout:?}");
    assert!(layout.pending().is_none(), "{layout:?}");
}

/// The next unit id `index`'s layout gives: each split reserved, made or
/// dropped, takes two, and ids are never reused.
fn next_id(store: &std::sync::Arc<dyn oss_blob::BlobStore>, index: &str) -> u32 {
    layout_of(store, index).next_unit_id()
}

/// Writes and refreshes `index` until a triggered split was tried and
/// dropped, then for `rounds` more; gives the layout's next unit id after
/// the try and at the end.
fn tried_once_then(
    cluster: &Cluster,
    index: &str,
    write: &dyn Fn(std::ops::Range<u32>),
    rounds: u32,
) -> (u32, u32) {
    let store = shared_store(cluster);
    // A new adaptive index's next id is 1: the first try takes 1 and 2.
    let mut at = 1_000;
    wait_for("a split is tried and dropped", 60, || {
        write(at..at + 50);
        at += 50;
        refresh(cluster, index);
        let layout = layout_of(&store, index);
        layout.next_unit_id() >= 3 && layout.pending().is_none()
    });
    let tried = next_id(&store, index);
    for _ in 0..rounds {
        write(at..at + 50);
        at += 50;
        refresh(cluster, index);
        std::thread::sleep(Duration::from_millis(100));
    }
    (tried, next_id(&store, index))
}

/// The reads of the index's descriptor so far. The split try restores the
/// unit from its descriptor, and nothing else in this test reads it while
/// writes and refreshes run (measured: none in five windows), unlike the
/// node's settings and lease reads, which land in every window.
fn index_gets(cluster: &Cluster) -> u64 {
    [S3Op::Get, S3Op::GetRange, S3Op::Head]
        .into_iter()
        .map(|op| cluster.sent_under(op, "indices/one"))
        .sum()
}

/// The descriptor reads `rounds` rounds of writes and a refresh of `index` make.
fn reads_over(
    cluster: &Cluster,
    index: &str,
    at: &mut u32,
    rounds: u32,
    write: &dyn Fn(std::ops::Range<u32>),
) -> u64 {
    let before = index_gets(cluster);
    for _ in 0..rounds {
        write(*at..*at + 50);
        *at += 50;
        refresh(cluster, index);
        std::thread::sleep(Duration::from_millis(100));
    }
    index_gets(cluster) - before
}

/// The fewest reads of five windows of ten rounds each: a split tried again
/// adds its build's reads to every window, so it stays visible in the least.
fn quietest(
    cluster: &Cluster,
    index: &str,
    at: &mut u32,
    write: &dyn Fn(std::ops::Range<u32>),
) -> u64 {
    (0..5)
        .map(|_| reads_over(cluster, index, at, 10, write))
        .min()
        .unwrap_or(0)
}

#[test]
fn a_unit_under_one_routing_value_is_not_split_and_its_try_is_not_repeated() {
    let cluster = one_node();
    create(&cluster, 0, "one");
    let write = |ids: std::ops::Range<u32>| bulk_same(&cluster, "one", ids);
    write(0..200);
    put_settings(&cluster, 0, r#"{"serverless.split.max_unit_bytes":"4096"}"#);
    std::thread::sleep(Duration::from_millis(500));
    let mut at = 1_000;
    // What the writes alone read of the index, with no split tried: the
    // least of five windows.
    let alone = quietest(&cluster, "one", &mut at, &write);
    // Counted from before the switch, as the try can land while the switch
    // settles, before any window opens.
    let before_switch = index_gets(&cluster);
    put_settings(&cluster, 0, r#"{"serverless.split.enabled":"true"}"#);
    std::thread::sleep(Duration::from_millis(500));
    // A publish past the size once the switch is seen tries a split: its
    // build restores the unit, then declines it. The switch reaches the
    // writer after the settings refresh, so the try is waited for, a window
    // at a time, rather than expected in the first. The settle counts as one
    // window of what the writes alone read.
    let mut windows = 1;
    let mut since_switch = index_gets(&cluster) - before_switch;
    for _ in 0..6 {
        if since_switch > alone * windows {
            break;
        }
        reads_over(&cluster, "one", &mut at, 10, &write);
        windows += 1;
        since_switch = index_gets(&cluster) - before_switch;
    }
    // A split tried again would add its build's reads to every window, so
    // the quietest one would still show them.
    let again = quietest(&cluster, "one", &mut at, &write);
    assert!(
        since_switch > alone * windows,
        "no build read the unit: {since_switch} descriptor reads in {windows} windows against {alone} a window with no split"
    );
    assert!(
        again <= alone + 1,
        "the split was tried again: {again} descriptor reads against {alone} with no split"
    );
    let store = shared_store(&cluster);
    // Declined before the reserve: no unit id taken, nothing pending.
    assert_eq!(next_id(&store, "one"), 1, "a split was reserved");
    let layout = layout_of(&store, "one");
    assert_eq!(layout.units().len(), 1, "no half left empty: {layout:?}");
    assert!(layout.pending().is_none(), "{layout:?}");
}

#[test]
fn a_split_that_keeps_failing_is_not_tried_again_on_each_publish() {
    let cluster = one_node();
    create(&cluster, 0, "fails");
    assert!(bulk(&cluster, 0, "fails", 0..200), "the first writes");
    // A deadline no hold meets: every try fails before its switch.
    put_settings(
        &cluster,
        0,
        r#"{"serverless.split.enabled":"true","serverless.split.max_unit_bytes":"4096","serverless.split.hold_millis":"1"}"#,
    );
    std::thread::sleep(Duration::from_millis(500));
    let write = |ids: std::ops::Range<u32>| assert!(bulk(&cluster, 0, "fails", ids), "writes");
    let (tried, last) = tried_once_then(&cluster, "fails", &write, 20);
    assert_eq!(tried, 3, "one try");
    assert_eq!(tried, last, "the split was tried again within its back-off");
    let layout = layout_of(&shared_store(&cluster), "fails");
    assert_eq!(layout.units().len(), 1, "{layout:?}");
    assert!(layout.pending().is_none(), "{layout:?}");
}
