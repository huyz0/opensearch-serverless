//! The release check passes only the released name while Java still holds
//! it as released.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

fn held(uuid: &str, open: bool, write_block: bool) -> JavaIndex {
    JavaIndex {
        uuid: uuid.to_owned(),
        open,
        shards: 1,
        routing_shards: 1,
        versions: [1, 1, 1],
        mapping: None,
        settings: Vec::new(),
        aliases: Vec::new(),
        write_block,
    }
}

fn check_with(answer: Result<Option<JavaIndex>, String>) -> (ReleaseOf<'static>, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&asked);
    let look: Look<'static> = Box::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
        answer.clone()
    });
    (ReleaseOf::new("logs", &held("U", true, true), look), asked)
}

fn status(result: Result<(), MetaError>) -> u16 {
    match result {
        Err(MetaError::Refused { status, .. }) => status,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_released_name_passes_while_java_holds_it_blocked_under_its_uuid() {
    let (check, asked) = check_with(Ok(Some(held("U", true, true))));
    check.check("logs").expect("passes");
    assert_eq!(asked.load(Ordering::Relaxed), 1, "asked afresh");
}

#[test]
fn another_name_is_refused_without_asking_java() {
    let (check, asked) = check_with(Ok(Some(held("U", true, true))));
    assert_eq!(status(check.check("other")), 409);
    assert_eq!(asked.load(Ordering::Relaxed), 0);
}

#[test]
fn a_changed_index_in_java_is_refused() {
    let moved = |at: usize| {
        let mut java = held("U", true, true);
        java.versions[at] += 1;
        Some(java)
    };
    for java in [
        None,
        moved(0),
        moved(1),
        moved(2),
        Some(held("V", true, true)),
        Some(held("U", false, true)),
        Some(held("U", true, false)),
    ] {
        let (check, _) = check_with(Ok(java.clone()));
        assert_eq!(status(check.check("logs")), 409, "{java:?}");
    }
    let (check, _) = check_with(Err("unreachable".to_owned()));
    assert_eq!(status(check.check("logs")), 503);
}

#[test]
fn a_planned_release_is_created_through_its_check_beside_a_check_refusing_java_names() {
    use oss_blob::{BlobStore, Emulator};
    use oss_meta::{DeleteMode, DescriptorStore, PitClock};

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
    let store = Arc::new(Emulator::new(1 << 24, 5));
    let descriptors = || {
        DescriptorStore::new(
            Arc::clone(&store) as Arc<dyn BlobStore>,
            "",
            DeleteMode::Conditional,
        )
        .expect("names")
        .check_creates_with(Arc::new(HeldByJava))
    };
    let clock: PitClock = Arc::new(|| 7);
    let service = crate::index_route::IndexService::new(descriptors(), clock, 1 << 16);
    let mut java = held("U", true, true);
    java.shards = 2;
    java.routing_shards = 4;
    java.mapping = Some(r#"{"properties":{"a":{"type":"keyword"}}}"#.to_owned());
    java.settings = [
        ("index.uuid", "U"),
        ("index.number_of_shards", "2"),
        (
            "index.routing.allocation.require.oss_storage_hybrid",
            "true",
        ),
        ("index.refresh_interval", "2s"),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
    .collect();
    let asked = super::super::plan(
        "logs",
        &java,
        &[(
            "index.serverless.storage.mode".to_owned(),
            "hybrid".to_owned(),
        )],
        super::super::plan::Stage::Blocked,
    )
    .expect("planned");
    let (check, looked) = check_with(Ok(Some(java)));
    let mut scratch = crate::doc_route::scratch::Detached::new(oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(8 << 20)
            .with_pool(oss_mem::Pool::RequestBodies, 8 << 20)
            .expect("pool"),
    ));
    service
        .create_released(
            &mut scratch,
            "logs",
            asked,
            &crate::index_route::Released {
                uuid: "U",
                check: &check,
                dry: false,
                following: None,
                arriving: false,
            },
        )
        .expect("created");
    assert_eq!(looked.load(Ordering::Relaxed), 1);
    let mut buf = vec![0u8; 1 << 16];
    let record = descriptors()
        .get("logs", &mut buf)
        .expect("read")
        .expect("there");
    assert_eq!((record.uuid.as_ref(), record.number_of_shards), ("U", 2));
    let settings = String::from_utf8_lossy(record.settings).into_owned();
    for part in [
        r#""index.blocks.write":"true""#,
        r#""index.number_of_routing_shards":4"#,
        r#""index.refresh_interval":"2s""#,
    ] {
        assert!(settings.contains(part), "{part} in {settings}");
    }
}
