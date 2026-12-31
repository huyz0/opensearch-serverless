//! A released index is created under Java's uuid, write-blocked, out of
//! buckets, asking only the release's own check.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_blob::{BlobStore, Emulator};
use oss_coordinator::indices::create::CreateRequest;
use oss_mem::{MemoryBudget, Pool};
use oss_meta::{CreateCheck, DeleteMode, DescriptorStore, MetaError, PitClock};

use super::*;
use crate::doc_route::scratch::Detached;

const BUF: usize = 1 << 16;

/// Refuses every name: the store's own check beside a stock cluster.
struct HeldByJava;

impl CreateCheck for HeldByJava {
    fn check(&self, name: &str) -> Result<(), MetaError> {
        Err(MetaError::Refused {
            status: 400,
            kind: "resource_already_exists_exception",
            reason: format!("[{name}] is held by the stock cluster"),
        })
    }
}

/// Passes `logs` only, counting its questions.
struct ReleaseOf(AtomicUsize);

impl CreateCheck for ReleaseOf {
    fn check(&self, name: &str) -> Result<(), MetaError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        if name == "logs" {
            Ok(())
        } else {
            Err(MetaError::Refused {
                status: 409,
                kind: "illegal_state_exception",
                reason: format!("[{name}] is not released"),
            })
        }
    }
}

fn descriptors(store: &Arc<Emulator>) -> DescriptorStore {
    DescriptorStore::new(
        Arc::clone(store) as Arc<dyn BlobStore>,
        "",
        DeleteMode::Conditional,
    )
    .expect("names")
    .check_creates_with(Arc::new(HeldByJava))
}

fn service(store: &Arc<Emulator>) -> IndexService {
    let clock: PitClock = Arc::new(|| 7);
    IndexService::new(descriptors(store), clock, BUF)
}

fn scratch() -> Detached {
    Detached::new(MemoryBudget::new(
        &oss_mem::BudgetConfig::new(8 << 20)
            .with_pool(Pool::RequestBodies, 8 << 20)
            .expect("pool"),
    ))
}

fn asked(settings: &[(&str, &str)]) -> CreateRequest {
    CreateRequest {
        shards: 3,
        explicit_shards: true,
        mapping: Some(r#"{"properties":{"a":{"type":"keyword"}}}"#.to_owned()),
        settings: settings
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Some((*v).to_owned())))
            .collect(),
        aliases: Vec::new(),
    }
}

fn settings_of(record: &oss_format::IndexRecord<'_>) -> String {
    String::from_utf8_lossy(record.settings).into_owned()
}

#[test]
fn a_released_index_keeps_javas_uuid_and_shards_and_is_created_write_blocked() {
    let store = Arc::new(Emulator::new(1 << 24, 5));
    let service = service(&store);
    let check = ReleaseOf(AtomicUsize::new(0));
    let released = Released {
        uuid: "java-uuid-1",
        check: &check,
        dry: false,
        following: None,
        arriving: false,
    };
    service
        .create_released(
            &mut scratch(),
            "logs",
            asked(&[
                ("index.refresh_interval", "5s"),
                ("index.number_of_routing_shards", "6"),
                ("index.serverless.bucket", "auto"),
            ]),
            &released,
        )
        .expect("created");
    assert_eq!(check.0.load(Ordering::Relaxed), 1, "asked once");
    let mut buf = vec![0u8; BUF];
    let record = descriptors(&store)
        .get("logs", &mut buf)
        .expect("read")
        .expect("there");
    assert_eq!(record.uuid, Cow::Borrowed("java-uuid-1"));
    assert_eq!(record.number_of_shards, 3);
    assert!(record.bucket.is_none(), "never in a bucket");
    assert!(record.mapping.as_deref().unwrap_or("").contains("keyword"));
    let settings = settings_of(&record);
    assert!(
        crate::metadata_block::holds_block(record.settings, "index.blocks.write"),
        "{settings}"
    );
    assert!(
        settings.contains("\"index.number_of_routing_shards\":6"),
        "{settings}"
    );
    assert!(
        settings.contains("\"index.refresh_interval\":\"5s\""),
        "{settings}"
    );
}

#[test]
fn a_release_asks_only_its_own_check_and_refuses_before_writing() {
    let store = Arc::new(Emulator::new(1 << 24, 5));
    let service = service(&store);
    let check = ReleaseOf(AtomicUsize::new(0));
    let released = Released {
        uuid: "u",
        check: &check,
        dry: false,
        following: None,
        arriving: false,
    };
    let refused = service
        .create_released(&mut scratch(), "other", asked(&[]), &released)
        .expect_err("not the release's name");
    assert_eq!(refused.status(), 409, "{refused:?}");
    let mut buf = vec![0u8; BUF];
    assert!(
        descriptors(&store)
            .get("other", &mut buf)
            .expect("read")
            .is_none()
    );
    let unknown = service
        .create_released(
            &mut scratch(),
            "logs",
            asked(&[("index.plugins.index_state_management.policy_id", "p")]),
            &released,
        )
        .expect_err("a setting a create does not read");
    assert_eq!(unknown.status(), 501, "{unknown:?}");
    let mut aliased = asked(&[]);
    aliased.aliases.push(("a".to_owned(), Vec::new()));
    let alias = service
        .create_released(&mut scratch(), "logs", aliased, &released)
        .expect_err("no alias");
    assert_eq!(alias.status(), 400, "{alias:?}");
    assert_eq!(check.0.load(Ordering::Relaxed), 1, "refused before asking");
    assert!(
        descriptors(&store)
            .get("logs", &mut buf)
            .expect("read")
            .is_none()
    );
}

#[test]
fn an_ordinary_create_still_asks_the_stores_check() {
    let store = Arc::new(Emulator::new(1 << 24, 5));
    let service = service(&store);
    let mut scratch = scratch();
    let mut caller = Caller::new(&mut scratch, None);
    let refused = service
        .create_as(&mut caller, "logs", asked(&[]))
        .expect_err("held by Java");
    assert_eq!(refused.status(), 400, "{refused:?}");
}

#[test]
fn a_dry_release_refuses_what_the_create_refuses_and_writes_nothing() {
    let store = Arc::new(Emulator::new(1 << 24, 5));
    let service = service(&store);
    let check = ReleaseOf(AtomicUsize::new(0));
    let dry = Released {
        uuid: "u",
        check: &check,
        dry: true,
        following: None,
        arriving: false,
    };
    service
        .create_released(&mut scratch(), "logs", asked(&[]), &dry)
        .expect("would be created");
    let mut bad = asked(&[]);
    bad.mapping = Some(r#"{"properties":{"a":{"type":"no_such_type"}}}"#.to_owned());
    let refused = service
        .create_released(&mut scratch(), "logs", bad, &dry)
        .expect_err("a mapping the create refuses");
    assert_eq!(refused.status(), 400, "{refused:?}");
    let routing = service
        .create_released(
            &mut scratch(),
            "logs",
            asked(&[("index.number_of_routing_shards", "4")]),
            &dry,
        )
        .expect_err("not a multiple of 3 shards");
    assert_eq!(routing.status(), 400, "{routing:?}");
    assert_eq!(
        check.0.load(Ordering::Relaxed),
        0,
        "a dry create asks nothing"
    );
    let mut buf = vec![0u8; BUF];
    assert!(
        descriptors(&store)
            .get("logs", &mut buf)
            .expect("read")
            .is_none()
    );
}

#[test]
fn an_ebs_only_node_releases_nothing() {
    let store = Arc::new(Emulator::new(1 << 24, 5));
    let mut service = service(&store);
    service.ebs_only = true;
    let check = ReleaseOf(AtomicUsize::new(0));
    let released = Released {
        uuid: "u",
        check: &check,
        dry: false,
        following: None,
        arriving: false,
    };
    let refused = service
        .create_released(&mut scratch(), "logs", asked(&[]), &released)
        .expect_err("ebs only");
    assert_eq!(refused.status(), 400, "{refused:?}");
    assert_eq!(check.0.load(Ordering::Relaxed), 0);
}

#[test]
fn a_release_is_refused_where_the_place_check_refuses_even_dry() {
    let store = Arc::new(Emulator::new(1 << 24, 5));
    let clock: PitClock = Arc::new(|| 7);
    // The place check refuses every name, as another cluster's slot would.
    let service = IndexService::new(
        descriptors(&store).place_creates_with(Arc::new(HeldByJava)),
        clock,
        BUF,
    );
    let check = ReleaseOf(AtomicUsize::new(0));
    for dry in [true, false] {
        let released = Released {
            uuid: "java-uuid-1",
            check: &check,
            dry,
            following: None,
            arriving: false,
        };
        let refused = service.create_released(&mut scratch(), "logs", asked(&[]), &released);
        assert_eq!(refused.unwrap_err().status(), 400, "dry {dry}");
    }
    assert_eq!(
        check.0.load(Ordering::Relaxed),
        0,
        "refused before its own check"
    );
}
