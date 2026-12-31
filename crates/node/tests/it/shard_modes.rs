//! docs/specs/shard-modes: a node creates an index with a shard mode and
//! routes its documents by the unit layout (AC-2, AC-3, AC-5), through REST
//! on one real node over the emulator.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use oss_blob::S3Op;
use oss_cluster::routing::{DocumentRouting, ShardMode, UnitLayout};
use suite_rig::{Cluster, wait_for};

fn one() -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    cluster
}

fn create(cluster: &Cluster, index: &str, settings: &str) -> suite_rig::Reply {
    cluster.call(
        0,
        "PUT",
        &format!("/{index}"),
        Some(&format!("{{\"settings\":{settings}}}")),
    )
}

#[test]
fn a_create_takes_the_javas_modes_and_refuses_anything_else() {
    let cluster = one();
    let made = create(
        &cluster,
        "ad",
        r#"{"index.serverless.shard_mode":"adaptive","number_of_shards":5}"#,
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let made = create(
        &cluster,
        "fx",
        r#"{"index":{"serverless.shard_mode":" Fixed ","number_of_shards":3}}"#,
    );
    assert_eq!(made.status, 200, "{}", made.text());
    for (index, mode, shards) in [("ad", "adaptive", 5), ("fx", "fixed", 3)] {
        let got = cluster.call(0, "GET", &format!("/{index}/_settings"), None);
        let text = got.text();
        assert_eq!(got.status, 200, "{text}");
        assert!(
            text.contains(&format!("\"shard_mode\":\"{mode}\"")),
            "{text}"
        );
        assert!(
            text.contains(&format!("\"number_of_shards\":\"{shards}\"")),
            "{text}"
        );
    }

    let bad = create(
        &cluster,
        "bad",
        r#"{"index.serverless.shard_mode":"bogus"}"#,
    );
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert!(
        bad.text()
            .contains("[index.serverless.shard_mode] must be [fixed] or [adaptive], got [bogus]"),
        "{}",
        bad.text()
    );
    let partitioned = create(
        &cluster,
        "part",
        r#"{"index.serverless.shard_mode":"fixed","number_of_shards":3,"index.routing_partition_size":2}"#,
    );
    assert_eq!(partitioned.status, 400, "{}", partitioned.text());
    assert_eq!(cluster.call(0, "HEAD", "/bad", None).status, 404);
    assert_eq!(cluster.call(0, "HEAD", "/part", None).status, 404);
}

/// Bulk-indexes `ids` with `refresh=true`, the odd ones under a routing value.
fn bulk(cluster: &Cluster, index: &str, ids: std::ops::Range<u32>) {
    let mut body = String::new();
    for id in ids {
        let routing = if id % 2 == 1 {
            format!(",\"routing\":\"r{id}\"")
        } else {
            String::new()
        };
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"d{id}\"{routing}}}}}\n{{\"n\":{id}}}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
}

/// The unit each hit of a search of `index` came from, by id.
fn hit_shards(cluster: &Cluster, index: &str) -> Vec<(String, u32)> {
    let r = cluster.call(
        0,
        "POST",
        &format!("/{index}/_search"),
        Some(r#"{"size":1000,"explain":true,"query":{"match_all":{}}}"#),
    );
    let text = r.text();
    assert_eq!(r.status, 200, "{text}");
    let mut out = Vec::new();
    for part in text.split(r#""_shard":"["#).skip(1) {
        let shard: u32 = part
            .split('[')
            .nth(1)
            .and_then(|s| s.split(']').next())
            .and_then(|s| s.parse().ok())
            .expect("a shard number");
        let id = part
            .split(r#""_id":""#)
            .nth(1)
            .and_then(|s| s.split('"').next())
            .expect("an id")
            .to_owned();
        out.push((id, shard));
    }
    out
}

#[test]
fn a_fixed_index_puts_and_finds_every_document_in_the_unit_its_layout_names() {
    let cluster = one();
    let made = create(
        &cluster,
        "fx",
        r#"{"index.serverless.shard_mode":"fixed","number_of_shards":3}"#,
    );
    assert_eq!(made.status, 200, "{}", made.text());
    bulk(&cluster, "fx", 0..200);
    for id in 200..230u32 {
        let put = cluster.call(
            0,
            "PUT",
            &format!("/fx/_doc/d{id}?refresh=true"),
            Some(&format!("{{\"n\":{id}}}")),
        );
        assert!(put.status == 200 || put.status == 201, "{}", put.text());
    }
    let layout = UnitLayout::initial(ShardMode::Fixed, 3).expect("layout");
    let legacy = DocumentRouting::legacy(3, 1).expect("legacy");
    let units = DocumentRouting::Units(&layout);
    let routing_of = |n: u32| (n < 200 && n % 2 == 1).then(|| format!("r{n}"));
    let mut differs = 0;
    let hits = hit_shards(&cluster, "fx");
    assert_eq!(hits.len(), 230);
    for (id, shard) in hits {
        let n: u32 = id[1..].parse().expect("a number");
        let routing = routing_of(n);
        let want = units.shard_for(&id, routing.as_deref()).expect("routes");
        assert_eq!(shard, want, "{id}");
        differs += usize::from(legacy.shard_for(&id, routing.as_deref()).expect("legacy") != want);
        let path = match &routing {
            Some(r) => format!("/fx/_doc/{id}?routing={r}"),
            None => format!("/fx/_doc/{id}"),
        };
        let got = cluster.call(0, "GET", &path, None);
        assert!(
            got.text().contains("\"found\":true"),
            "{path}: {}",
            got.text()
        );
    }
    // Core's function would have put some of them elsewhere.
    assert!(differs > 10, "{differs}");
}

#[test]
fn an_adaptive_index_is_one_unit_whatever_it_declares() {
    let cluster = one();
    let made = create(
        &cluster,
        "ad",
        r#"{"index.serverless.shard_mode":"adaptive","number_of_shards":4}"#,
    );
    assert_eq!(made.status, 200, "{}", made.text());
    bulk(&cluster, "ad", 0..50);
    let hits = hit_shards(&cluster, "ad");
    assert_eq!(hits.len(), 50);
    assert!(hits.iter().all(|(_, shard)| *shard == 0));
    let refresh = cluster.call(0, "POST", "/ad/_refresh", None);
    assert!(refresh.text().contains("\"total\":1"), "{}", refresh.text());
    let count = cluster.call(0, "GET", "/ad/_count", None);
    assert!(count.text().contains("\"count\":50"), "{}", count.text());
    // Only unit 0 has a head: the declared shards 1 to 3 are no units.
    assert!(cluster.owner_slot("ad", 0).is_some());
    assert!((1..4).all(|s| cluster.owner_slot("ad", s).is_none()));
}

/// The store the cluster's nodes share, as a process outside it reaches it.
fn shared_store(cluster: &Cluster) -> std::sync::Arc<dyn oss_blob::BlobStore> {
    let (endpoint, bucket, region, access, secret) = cluster.store();
    std::sync::Arc::new(
        oss_blob::S3Store::new(oss_blob::S3Config::new(
            &endpoint,
            bucket,
            region,
            oss_blob::Credentials::new(access, secret),
        ))
        .expect("a store"),
    )
}

/// The cluster's descriptors, recording changes where the nodes look.
fn descriptors(store: &std::sync::Arc<dyn oss_blob::BlobStore>) -> oss_meta::DescriptorStore {
    oss_meta::DescriptorStore::new(
        std::sync::Arc::clone(store),
        "",
        oss_meta::DeleteMode::Tombstone,
    )
    .expect("descriptors")
    .record_changes_in(
        oss_meta::ChangeStripes::new(std::sync::Arc::clone(store), "").expect("stripes"),
    )
}

/// Swaps index `name`'s layout for what `change` makes of it.
fn swap_layout(
    descriptors: &oss_meta::DescriptorStore,
    name: &str,
    change: impl Fn(&UnitLayout) -> UnitLayout,
) -> (String, UnitLayout, Option<String>) {
    let mut buf = vec![0u8; 1 << 20];
    let found = descriptors.resolve(name, &mut buf).expect("resolves");
    let oss_meta::Target::Index(record) = found.target else {
        panic!("{name} is an index");
    };
    let layout = UnitLayout::parse(record.unit_layout.expect("a layout")).expect("layout");
    let next = change(&layout);
    let mut bytes = vec![0u8; 4096];
    let n = next.to_record().write(&mut bytes).expect("write");
    let mut updated = record.clone();
    updated.unit_layout = Some(&bytes[..n]);
    updated.number_of_shards = next.next_unit_id();
    let mut out = vec![0u8; 1 << 20];
    descriptors
        .update(
            oss_meta::HeldAt::unsealed(found.generation),
            &updated,
            &mut out,
        )
        .expect("updates")
        .expect("the swap lands");
    (
        record.uuid.to_string(),
        layout,
        record.mapping.as_deref().map(str::to_owned),
    )
}

fn layout_of(descriptors: &oss_meta::DescriptorStore, name: &str) -> UnitLayout {
    let mut buf = vec![0u8; 1 << 20];
    let record = descriptors
        .get(name, &mut buf)
        .expect("reads")
        .expect("an index");
    UnitLayout::parse(record.unit_layout.expect("a layout")).expect("layout")
}

/// Grants every reservation.
struct Granted;

impl oss_writer::index::MergeGate for Granted {
    fn try_start(&self, _: u64) -> Option<Box<dyn oss_writer::index::MergeGuard>> {
        Some(Box::new(()))
    }
}

#[test]
fn a_search_reads_the_live_units_from_the_descriptor_once_unit_0_is_retired_and_gone() {
    let cluster = one();
    let made = create(
        &cluster,
        "sp",
        r#"{"index.serverless.shard_mode":"adaptive"}"#,
    );
    assert_eq!(made.status, 200, "{}", made.text());
    bulk(&cluster, "sp", 0..40);
    // A search opens unit 0 here before the split, as a serving node has.
    wait_for("unit 0 serves the search", 30, || {
        let count = cluster.call(0, "GET", "/sp/_count", None).text();
        count.contains("\"count\":40") && count.contains("\"total\":1")
    });
    let store = shared_store(&cluster);
    let descriptors = descriptors(&store);
    // The halves built from unit 0's published commit, as a split does, then
    // the layout switched and unit 0's commit reclaimed.
    let current = layout_of(&descriptors, "sp");
    let split = current.plan_split(0).expect("plan");
    let mut buf = vec![0u8; 1 << 20];
    let record = descriptors
        .get("sp", &mut buf)
        .expect("reads")
        .expect("an index");
    let uuid = record.uuid.to_string();
    let mapping =
        oss_writer::mapping::Mapping::from_descriptor(record.mapping.as_deref()).expect("mapping");
    let scratch = oss_testkit::TempDir::new("split-search");
    let built = oss_writer::split::build(
        &store,
        "",
        oss_writer::split::SplitIndex {
            name: "sp",
            uuid: &uuid,
        },
        &current,
        split,
        &mapping,
        scratch.path(),
        &mut vec![0u8; 1 << 16],
        &Granted,
        1,
        &mut |_, _| Ok(()),
    )
    .expect("built");
    assert_eq!(built.left.docs + built.right.docs, 40);
    swap_layout(&descriptors, "sp", |l| l.apply(split).expect("apply"));
    let key = oss_format::ShardRef {
        index: "sp",
        uuid: &uuid,
        shard: 0,
    }
    .manifest_key("")
    .expect("key");
    let mut reg = vec![0u8; 1 << 20];
    let generation = store
        .read_register(&key, &mut reg)
        .expect("reads")
        .expect("unit 0's commit")
        .generation;
    assert!(store.delete_register(&key, generation).expect("deletes"));
    wait_for("the search plans from the split layout", 30, || {
        let count = cluster.call(0, "GET", "/sp/_count", None).text();
        count.contains("\"count\":40") && count.contains("\"total\":2")
    });
    let hits = hit_shards(&cluster, "sp");
    assert_eq!(hits.len(), 40);
    assert!(
        hits.iter()
            .all(|(_, s)| *s == split.left.id || *s == split.right.id)
    );
    // The plan reads the layout from the confirmed cache: twenty searches
    // within a window make no descriptor read each (the node's own lease and
    // stripe reads still run beside them).
    let gets = || {
        [S3Op::Get, S3Op::GetRange, S3Op::Head]
            .into_iter()
            .map(|op| cluster.sent(op))
            .sum::<u64>()
    };
    let before = gets();
    for _ in 0..20 {
        let count = cluster.call(0, "GET", "/sp/_count", None).text();
        assert!(count.contains("\"count\":40"), "{count}");
    }
    let made = gets() - before;
    assert!(made < 10, "{made} reads for 20 searches");
}

#[test]
fn a_node_opening_a_unit_whose_split_is_pending_drops_the_split_first() {
    let cluster = one();
    let made = create(
        &cluster,
        "pd",
        r#"{"index.serverless.shard_mode":"adaptive"}"#,
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let store = shared_store(&cluster);
    let descriptors = descriptors(&store);
    let (_, before, _) = swap_layout(&descriptors, "pd", |l| {
        l.with_pending(l.plan_split(0).expect("plan"))
            .expect("pending")
    });
    assert!(layout_of(&descriptors, "pd").pending().is_some());
    // The first write opens unit 0 on this node.
    let put = cluster.call(0, "PUT", "/pd/_doc/a?refresh=true", Some(r#"{"n":1}"#));
    assert!(put.status == 200 || put.status == 201, "{}", put.text());
    let after = layout_of(&descriptors, "pd");
    assert!(after.pending().is_none(), "the pending split was dropped");
    assert_eq!(
        after.next_unit_id(),
        before.next_unit_id() + 2,
        "its ids stay used"
    );
    assert_eq!(after.units(), before.units());
}
