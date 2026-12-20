//! docs/specs/ebs-copy-confirm AC-23: a booted node answers signed copy
//! confirmations `Off` by default, and with `OSS_EBS_COPY_CONFIRM` on
//! confirms through its holder once it holds its lease; a second process
//! with the same node id is refused at start and leaves the first's holdings
//! record its own.

#![cfg(all(feature = "reader", feature = "writer"))]

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::FsStore;
use oss_cluster::lease::SystemClock;
use oss_cluster::transport_secret::TransportSecretStore;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::boot::{Node, NodeConfig, start};
use oss_node::cost_tap::{CostTap, Path as ZonePath};
use oss_testkit::{TempDir, budget};
use oss_transport::actions::copy_confirm::{
    COPY_CONFIRM_ACTION, CopyConfirmRequest, CopyConfirmResponse, Refusal,
};
use oss_transport::auth::{AuthConfig, Authenticator, MAC_HEADER, SecretSource, Secrets, identity};
use oss_transport::client::{Call, Client, ClientConfig, PeerId};
use oss_transport::stream::{Input, Output, TaskId};

struct Fixed(Arc<Secrets>);

impl SecretSource for Fixed {
    fn secrets(&self) -> Option<Arc<Secrets>> {
        Some(Arc::clone(&self.0))
    }

    fn refresh(&self) {}
}

fn now_millis() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn node(root: &Path, copies: &Path, confirm: &str) -> Result<Node, oss_node::boot::BootError> {
    // The host's own disk may be past stock's marks; placement by disk
    // class has tests of its own.
    let store: Arc<dyn oss_blob::BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(
            &[(
                "cluster.routing.allocation.disk.threshold_enabled",
                Some("false"),
            )],
            &mut buf,
        )
        .unwrap();
    let (root, copies) = (root.display().to_string(), copies.display().to_string());
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_LOCAL_COPY_DIR" => Some(copies.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("1048576".to_owned()),
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("1000".to_owned()),
        "OSS_EBS_COPY_CONFIRM" => Some(confirm.to_owned()),
        _ => None,
    };
    start(&NodeConfig::from_lookup(lookup).expect("valid"))
}

/// Sends `request` to `node`, signed with the cluster's transport secret.
fn confirm(node: &Node, root: &Path, request: &CopyConfirmRequest) -> CopyConfirmResponse {
    confirm_tapped(node, root, request, None)
}

/// [`confirm`] over a client whose exchanges `tap` counts, the holder in
/// `zone`.
fn confirm_tapped(
    node: &Node,
    root: &Path,
    request: &CopyConfirmRequest,
    tap: Option<(Arc<CostTap>, &str)>,
) -> CopyConfirmResponse {
    let store = Arc::new(FsStore::new(root).unwrap());
    let secrets = TransportSecretStore::new(store, "", Arc::new(SystemClock))
        .unwrap()
        .read()
        .unwrap();
    let auth = Authenticator::new(
        AuthConfig {
            identity: identity("tester", "e1"),
            window_millis: 60_000,
            replay_capacity: 64,
        },
        Arc::new(Fixed(Arc::new(secrets))),
        Arc::new(now_millis),
    );
    let budget = MemoryBudget::new(
        &BudgetConfig::new(16 << 20)
            .with_pool(Pool::Transport, 16 << 20)
            .unwrap(),
    );
    let client = Client::new(ClientConfig::default(), budget);
    let zone = tap.map(|(tap, zone)| {
        assert!(client.set_tap(tap));
        Arc::from(zone)
    });
    let mut message = Vec::new();
    request
        .write(&mut Output::new(&mut message, 1 << 20))
        .unwrap();
    let peer = PeerId {
        address: node.transport_addr(),
        ephemeral_id: Some(node.ephemeral_id().to_owned()),
        zone,
    };
    // Refused as starting until the holder has reconciled its record. Each
    // try is signed anew: the node refuses a signature it has seen as a
    // replay, so resending the first one could never be answered.
    let until = Instant::now().checked_add(Duration::from_secs(10)).unwrap();
    loop {
        let mac = auth
            .sign(
                COPY_CONFIRM_ACTION,
                &message,
                &node.transport_identity(),
                &[],
            )
            .unwrap();
        let headers = [(MAC_HEADER.to_owned(), mac)];
        let call = Call {
            action: COPY_CONFIRM_ACTION,
            headers: &headers,
            compress: false,
            deadline: Instant::now().checked_add(Duration::from_secs(10)).unwrap(),
        };
        match client.call(&peer, call, |out| out.bytes(&message)) {
            Ok(answer) => {
                return CopyConfirmResponse::read(&mut Input::new(answer.message())).unwrap();
            }
            Err(_) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("{e:?}"),
        }
    }
}

fn request(index_uuid: &str) -> CopyConfirmRequest {
    CopyConfirmRequest {
        parent: TaskId::EMPTY,
        index_uuid: index_uuid.to_owned(),
        index_name: Some("logs".to_owned()),
        shard: 0,
        term: 1,
        generation: 1,
        base: None,
        files: Vec::new(),
        release: false,
        deadline_millis: None,
        bulk: false,
        sources: Vec::new(),
        claim: false,
    }
}

#[test]
fn off_by_default_a_confirmation_is_refused_off() {
    let dir = TempDir::new("ebs-confirm-off");
    let (root, copies) = (dir.path().join("store"), dir.path().join("copies"));
    let node = node(&root, &copies, "false").expect("starts");
    assert_eq!(
        confirm(&node, &root, &request("u1")),
        CopyConfirmResponse::Refused(Refusal::Off)
    );
}

#[test]
fn on_the_holder_confirms_and_a_duplicate_process_leaves_it_owning_its_record() {
    let dir = TempDir::new("ebs-confirm-on");
    let root = dir.path().join("store");
    let a = node(&root, &dir.path().join("copies-a"), "true").expect("starts");
    let confirmed = CopyConfirmResponse::Confirmed {
        ephemeral_id: a.ephemeral_id().to_owned(),
    };
    assert_eq!(confirm(&a, &root, &request("u1")), confirmed);
    assert_eq!(
        confirm(&a, &root, &request("u/1")),
        CopyConfirmResponse::Refused(Refusal::CopyFailed)
    );
    // Another process with the same node id is refused at start, and has
    // not taken the record away.
    assert!(node(&root, &dir.path().join("copies-b"), "true").is_err());
    assert_eq!(confirm(&a, &root, &request("u2")), confirmed);
}

#[test]
fn a_confirmation_asked_of_a_holder_in_another_zone_costs_its_frame_bytes_between_zones() {
    let dir = TempDir::new("ebs-confirm-zones");
    let root = dir.path().join("store");
    let holder = node(&root, &dir.path().join("copies"), "true").expect("starts");
    let confirmed = CopyConfirmResponse::Confirmed {
        ephemeral_id: holder.ephemeral_id().to_owned(),
    };
    // Untapped until the holder answers, so no refusal is counted.
    assert_eq!(confirm(&holder, &root, &request("u1")), confirmed);
    let tap = Arc::new(CostTap::new(Some("a")));
    let asked = Some((tap.clone(), "b"));
    assert_eq!(
        confirm_tapped(&holder, &root, &request("u2"), asked),
        confirmed
    );
    let (sent, received) = tap.bytes(ZonePath::CrossZone, Some(COPY_CONFIRM_ACTION));
    assert!(sent > 0 && received > 0, "{sent} {received}");
    assert_eq!(tap.bytes(ZonePath::CrossZone, None), (sent, received));
    // docs/specs/ebs-cost-meter AC-7: the holder's record claim and its
    // confirmations are state operations, counted in its node stats.
    let stats = support::request(
        holder.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_cost",
        None,
    )
    .text();
    let body: serde_json::Value = serde_json::from_str(&stats).unwrap();
    let cost = &body["nodes"].as_object().unwrap().values().next().unwrap()["serverless_cost"];
    let ops = ["read", "swap", "create"]
        .iter()
        .map(|k| cost["state_ops"][k].as_u64().unwrap())
        .fold(0, u64::saturating_add);
    assert!(ops > 0, "{stats}");
    budget::check(
        "ebs.copy_confirm.ask.cross_zone_bytes",
        sent.saturating_add(received),
        "one signed confirmation of a shard with no files, asked by a node in zone a of a holder in zone b",
    );
}

/// The shards node `n1`'s holdings record names.
fn recorded(root: &Path) -> Vec<String> {
    let state = oss_blob::state::BlobState::new(Arc::new(FsStore::new(root).unwrap()));
    let mut found = Vec::new();
    oss_cluster::holdings::Holdings::read(&state, "", "n1", &mut |s| found.push(s.to_owned()))
        .unwrap();
    found.sort();
    found
}

/// Node `n1`'s record lines: each shard with its index's name.
fn lines(root: &Path) -> Vec<(String, Option<String>)> {
    let state = oss_blob::state::BlobState::new(Arc::new(FsStore::new(root).unwrap()));
    let mut found = Vec::new();
    oss_cluster::holdings::Holdings::read_lines(&state, "", "n1", &mut |s, i| {
        found.push((s.to_owned(), i.map(str::to_owned)));
    })
    .unwrap();
    found.sort();
    found
}

// docs/specs/ebs-copy-confirm AC-37
#[test]
fn a_restarted_holder_records_exactly_what_its_disk_holds() {
    let dir = TempDir::new("ebs-confirm-restart");
    let root = dir.path().join("store");
    let copies = dir.path().join("copies");
    let first = node(&root, &copies, "true").expect("starts");
    assert!(matches!(
        confirm(&first, &root, &request("u1")),
        CopyConfirmResponse::Confirmed { .. }
    ));
    drop(first);
    assert_eq!(recorded(&root), ["u1/0"]);
    // docs/specs/ebs-repair-walk AC-2: the index's name is recorded; taken
    // off, the restart's reconcile writes it back from the pins.
    assert_eq!(lines(&root), [("u1/0".to_owned(), Some("logs".to_owned()))]);
    {
        let state: Arc<dyn oss_blob::StateStore> = Arc::new(oss_blob::state::BlobState::new(
            Arc::new(FsStore::new(&root).unwrap()),
        ));
        let other = oss_cluster::holdings::Holdings::claim(state, "", "n1", "other").unwrap();
        other.remove("u1/0").unwrap();
        other.add("u1/0").unwrap();
    }
    assert_eq!(lines(&root), [("u1/0".to_owned(), None)]);
    // The index the shard belongs to exists: a restart lets go of the
    // shards of an index that does not (docs/specs/ebs-repair-walk AC-7).
    oss_meta::DescriptorStore::new(
        Arc::new(FsStore::new(&root).unwrap()),
        "",
        oss_meta::DeleteMode::Tombstone,
    )
    .unwrap()
    .create(
        &oss_format::IndexRecord::new("logs", "u1", 1),
        1,
        &mut vec![0u8; 1 << 16],
    )
    .unwrap();
    // The same disk: its pins hold the shard, so the record keeps it. The
    // holder answers only once reconciled.
    let same = node(&root, &copies, "true").expect("restarts");
    assert!(matches!(
        confirm(&same, &root, &request("u2")),
        CopyConfirmResponse::Confirmed { .. }
    ));
    drop(same);
    assert_eq!(recorded(&root), ["u1/0", "u2/0"]);
    assert_eq!(
        lines(&root),
        [
            ("u1/0".to_owned(), Some("logs".to_owned())),
            ("u2/0".to_owned(), Some("logs".to_owned()))
        ]
    );
    // A new disk holds nothing: the record lets both shards go.
    let empty = node(&root, &dir.path().join("empty"), "true").expect("restarts");
    assert!(matches!(
        confirm(&empty, &root, &request("u3")),
        CopyConfirmResponse::Confirmed { .. }
    ));
    drop(empty);
    assert_eq!(recorded(&root), ["u3/0"]);
}
