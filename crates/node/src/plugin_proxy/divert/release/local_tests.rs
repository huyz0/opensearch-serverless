//! This cluster's side of a release's end over an emulated catalog: the
//! release's write block is lifted and its index removed only while the
//! name still holds the incarnation the release created.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_coordinator::indices::create::CreateRequest;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_meta::{ClusterConfig, CreateCheck, DeleteMode, DescriptorStore, MetaError};

use super::super::ports::Local;
use super::super::source::StockSource;
use super::Here;
use crate::doc_route::scratch::Detached;
use crate::index_delete::{DeleteService, NoSnapshots};
use crate::index_route::{IndexService, Released};
use crate::settings_route::SettingsService;

const BUF: usize = 1 << 16;

/// Passes every name.
struct Any;

impl CreateCheck for Any {
    fn check(&self, _: &str) -> Result<(), MetaError> {
        Ok(())
    }
}

struct Catalog {
    store: Arc<dyn BlobStore>,
    indices: IndexService,
    settings: SettingsService,
    deletes: DeleteService,
    budget: MemoryBudget,
}

fn catalog() -> Catalog {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 24, 9));
    let config = ClusterConfig::new(Arc::clone(&store), "stock/").expect("base");
    let mut buf = vec![0_u8; 1 << 20];
    let first = config.read(&mut buf).expect("read");
    config
        .set_once(
            crate::settings::formed::FORMED,
            "blob+stock",
            first,
            &mut buf,
        )
        .expect("formed");
    let descriptors = || DescriptorStore::new(Arc::clone(&store), "own/", DeleteMode::Conditional);
    let budget = MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::RequestBodies, 32 << 20)
            .expect("pool"),
    );
    Catalog {
        indices: IndexService::new(descriptors().expect("names"), Arc::new(|| 7), BUF),
        settings: SettingsService::new(descriptors().expect("names"), BUF, false),
        deletes: DeleteService::new(
            (&crate::meta_registers::MetaRegisters::default(), &store),
            "own/",
            DeleteMode::Conditional,
            Arc::new(|| 7),
            Arc::new(NoSnapshots),
            BUF,
            8,
        )
        .expect("deletes"),
        store,
        budget,
    }
}

/// Creates `logs` as a release does, under `uuid`.
fn released(at: &Catalog, uuid: &str) {
    let asked = CreateRequest {
        shards: 1,
        explicit_shards: true,
        mapping: Some(r#"{"properties":{"a":{"type":"keyword"}}}"#.to_owned()),
        settings: vec![("index.refresh_interval".to_owned(), Some("5s".to_owned()))],
        aliases: Vec::new(),
    };
    let check = Any;
    at.indices
        .create_released(
            &mut Detached::new(at.budget.clone()),
            "logs",
            asked,
            &Released {
                uuid,
                check: &check,
                dry: false,
                following: None,
                arriving: false,
            },
        )
        .expect("created");
}

fn block(at: &Catalog) -> Option<String> {
    at.settings
        .index_setting("logs", "index.blocks.write")
        .expect("read")
}

#[test]
fn the_block_is_lifted_and_the_index_removed_only_for_the_releases_incarnation() {
    let at = catalog();
    released(&at, "U1");
    let source = StockSource::open(Arc::clone(&at.store), "own/", "stock/").expect("source");
    let here = Here {
        indices: &at.indices,
        settings: &at.settings,
        deletes: &at.deletes,
        source: &source,
        budget: &at.budget,
    };
    assert_eq!(block(&at).as_deref(), Some("true"));
    assert!(
        !here.lift("logs", "U2").expect("asked"),
        "another incarnation"
    );
    assert_eq!(block(&at).as_deref(), Some("true"), "left as it was");
    assert!(!here.lift("other", "U1").expect("asked"), "no such index");
    assert!(here.lift("logs", "U1").expect("lifted"));
    assert_eq!(block(&at), None);
    assert_eq!(
        at.settings
            .index_setting("logs", "index.refresh_interval")
            .expect("read")
            .as_deref(),
        Some("5s"),
        "every other setting kept"
    );
    assert!(
        here.lift("logs", "U1").expect("again"),
        "nothing left to lift"
    );
    assert!(
        !here.remove("logs", "U1").expect("asked"),
        "a lifted copy may be the only one"
    );
    at.settings
        .set_write_block("logs", true)
        .expect("blocked again");
    assert!(
        !here.remove("logs", "U2").expect("asked"),
        "another incarnation"
    );
    let mut scratch = Detached::new(at.budget.clone());
    assert_eq!(
        at.indices.held_uuid(&mut scratch, "logs").expect("read"),
        Some("U1".to_owned())
    );
    assert!(here.remove("logs", "U1").expect("removed"));
    assert_eq!(
        at.indices.held_uuid(&mut scratch, "logs").expect("read"),
        None
    );
    assert!(!here.lift("logs", "U1").expect("asked"), "gone");
    assert!(!here.remove("logs", "U1").expect("asked"), "already gone");
}
