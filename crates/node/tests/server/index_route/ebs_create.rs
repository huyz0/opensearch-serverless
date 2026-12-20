//! docs/specs/ebs-accept AC-1: a create makes an `ebs` index only on a
//! fleet that writes the quorum log, under the switch, with every live node
//! serving `ebs`, and never into a shared bucket.

use std::sync::atomic::AtomicBool;

use oss_node::ebs_accept::EbsAccept;
use oss_node::writer::LiveLeases;

use super::*;

const EBS: &str =
    r#"{"settings":{"index.serverless.storage.mode":"ebs","index.serverless.bucket":"off"}}"#;

fn lease(id: &str, ebs: bool) -> oss_format::NodeLease {
    let mut l = oss_format::NodeLease::new(id, "e", "127.0.0.1:1", 0);
    l.caps.ebs = ebs;
    l
}

/// A rig whose creates join buckets, under `service`'s other options.
fn ebs_rig(quorum: bool, fleet: &[oss_format::NodeLease]) -> Rig {
    rig_with(quorum, fleet, false)
}

/// A rig as `ebs_rig`, or, when `only`, as a node of a cluster that keeps
/// its shards' registers on the state group assembles one: every index
/// `ebs`, no bucket join.
fn rig_with(quorum: bool, fleet: &[oss_format::NodeLease], only: bool) -> Rig {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let clock: PitClock = Arc::new(|| NOW);
    let descriptors = || {
        DescriptorStore::new(
            Arc::clone(&store) as Arc<dyn BlobStore>,
            "",
            DeleteMode::Conditional,
        )
        .expect("names")
    };
    let live = Arc::new(LiveLeases::default());
    live.set(fleet.to_vec().into());
    let mut service = IndexService::new(descriptors(), clock, BUF);
    if !only {
        service = service.with_bucket_join(
            Arc::new(|group, _, _| Ok(format!("b-{group}"))),
            Arc::new(|_, _| Ok(())),
        );
    }
    let service = service
        .with_ebs_only(only)
        .with_quorum_writes(quorum)
        .with_ebs(EbsAccept::new(Arc::new(AtomicBool::new(true)), Some(live)));
    let budget = MemoryBudget::new(&support::budget_config());
    let router = routes(Router::new(), Arc::new(service)).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig {
        server,
        descriptors: descriptors(),
        store,
    }
}

fn format_of(r: &Rig, name: &str) -> Option<i64> {
    let mut buf = vec![0u8; BUF];
    Some(r.descriptors.get(name, &mut buf).expect("read")?.format)
}

// docs/specs/ebs-accept AC-1
#[test]
fn an_ebs_index_needs_the_quorum_log_and_every_node_serving_it() {
    let r = ebs_rig(true, &[lease("a", true), lease("b", true)]);
    let made = call(&r, "PUT", "/logs", Some(EBS));
    assert_eq!(made.status, 200, "{}", made.text());
    assert_eq!(format_of(&r, "logs"), Some(oss_format::EBS_FORMAT));

    let r = ebs_rig(false, &[lease("a", true)]);
    let no_log = call(&r, "PUT", "/logs", Some(EBS));
    assert_eq!(no_log.status, 501, "{}", no_log.text());
    assert!(
        no_log.text().contains("quorum write log"),
        "{}",
        no_log.text()
    );
    assert_eq!(format_of(&r, "logs"), None);

    let r = ebs_rig(true, &[lease("a", true), lease("java", false)]);
    let mixed = call(&r, "PUT", "/logs", Some(EBS));
    assert_eq!(mixed.status, 501, "{}", mixed.text());
    assert!(mixed.text().contains("[java]"), "{}", mixed.text());
    assert_eq!(format_of(&r, "logs"), None);
}

// docs/specs/ebs-accept AC-4
#[test]
fn an_ebs_index_never_joins_a_shared_bucket() {
    let r = ebs_rig(true, &[lease("a", true)]);
    let joins = r#"{"settings":{"index.serverless.storage.mode":"ebs"}}"#;
    let refused = call(&r, "PUT", "/logs", Some(joins));
    assert_eq!(refused.status, 501, "{}", refused.text());
    assert!(
        refused.text().contains("shared bucket"),
        "{}",
        refused.text()
    );
    assert_eq!(format_of(&r, "logs"), None);
    let plain = call(&r, "PUT", "/plain", Some("{}"));
    assert_eq!(plain.status, 200, "{}", plain.text());
    assert_eq!(bucket_of(&r, "plain").as_deref(), Some("b-plain"));
}

// docs/specs/ebs-accept AC-4
#[test]
fn an_ebs_index_is_created_with_two_copies_or_more() {
    let r = ebs_rig(true, &[lease("a", true)]);
    let one = r#"{"settings":{"index.serverless.storage.mode":"ebs","index.serverless.bucket":"off","index.serverless.copies.min":1}}"#;
    let refused = call(&r, "PUT", "/logs", Some(one));
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused.text().contains("ebs index needs"),
        "{}",
        refused.text()
    );
    assert_eq!(format_of(&r, "logs"), None);

    let three = one.replace(":1}", ":3}");
    let made = call(&r, "PUT", "/logs", Some(&three));
    assert_eq!(made.status, 200, "{}", made.text());
    let plain = call(
        &r,
        "PUT",
        "/plain",
        Some(r#"{"settings":{"index.serverless.copies.min":1}}"#),
    );
    assert_eq!(
        plain.status,
        200,
        "a plain index takes one: {}",
        plain.text()
    );
}

// docs/specs/metadata-on-state AC-39
#[test]
fn on_a_cluster_with_shards_on_the_group_a_stock_create_makes_an_ebs_index() {
    let r = rig_with(true, &[lease("a", true)], true);
    let made = call(&r, "PUT", "/logs", Some("{}"));
    assert_eq!(made.status, 200, "{}", made.text());
    assert_eq!(format_of(&r, "logs"), Some(oss_format::EBS_FORMAT));
    let mut buf = vec![0u8; BUF];
    let rec = r
        .descriptors
        .get("logs", &mut buf)
        .expect("read")
        .expect("made");
    let settings = std::str::from_utf8(rec.settings).expect("text");
    assert!(
        settings.contains(r#""index.serverless.storage.mode":"ebs""#),
        "the mode is written down: {settings}"
    );
    assert_eq!(rec.bucket, None, "no shared bucket");
    let bare = call(&r, "PUT", "/bare", None);
    assert_eq!(bare.status, 200, "{}", bare.text());
    assert_eq!(format_of(&r, "bare"), Some(oss_format::EBS_FORMAT));
    let null = r#"{"settings":{"index.serverless.storage.mode":null}}"#;
    let made = call(&r, "PUT", "/null", Some(null));
    assert_eq!(made.status, 200, "{}", made.text());
    assert_eq!(format_of(&r, "null"), Some(oss_format::EBS_FORMAT));

    let joins = r#"{"settings":{"index.serverless.bucket":"auto"}}"#;
    let refused = call(&r, "PUT", "/joins", Some(joins));
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused.text().contains("shared bucket"),
        "{}",
        refused.text()
    );
    assert_eq!(format_of(&r, "joins"), None);

    let hybrid = r#"{"settings":{"index.serverless.storage.mode":"hybrid"}}"#;
    let refused = call(&r, "PUT", "/old", Some(hybrid));
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused.text().contains("serverless.state.shards.backend"),
        "{}",
        refused.text()
    );
    assert_eq!(format_of(&r, "old"), None);
}

// docs/specs/metadata-on-state AC-39
#[test]
fn on_a_cluster_with_shards_on_the_group_a_create_it_cannot_place_yet_is_asked_again() {
    let r = rig_with(true, &[], true);
    let bad = r#"{"settings":{"index.serverless.copies.min":1}}"#;
    let fixable = call(&r, "PUT", "/logs", Some(bad));
    assert_eq!(
        fixable.status,
        400,
        "what the client can fix first: {}",
        fixable.text()
    );
    let early = call(&r, "PUT", "/logs", Some("{}"));
    assert_eq!(early.status, 503, "{}", early.text());
    assert!(early.text().contains("members"), "{}", early.text());
    assert_eq!(format_of(&r, "logs"), None);

    let r = rig_with(true, &[lease("a", true), lease("java", false)], true);
    let mixed = call(&r, "PUT", "/logs", Some("{}"));
    assert_eq!(mixed.status, 503, "{}", mixed.text());
    assert_eq!(format_of(&r, "logs"), None);
}
