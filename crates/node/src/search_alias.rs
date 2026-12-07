//! A search naming an alias of one index.
//!
//! The reader opens concrete indexes only. A request whose `index` path
//! parameter is no open or openable index asks the alias source once; an alias
//! of one index is then served as that index, so every later step, and every
//! hit's `_index`, carries the concrete name. A name that is an index never
//! reaches the source: the open the search makes anyway is the probe.

use std::sync::Arc;

use oss_blob::BlobStore;
#[cfg(feature = "coordinator")]
use oss_mem::MemoryBudget;
use oss_mem::Pool;
use oss_meta::{DescriptorStore, Target};
use oss_rest::{Exception, RestError};

use super::{Answer, SearchService};

/// What the members of an alias are read from.
pub trait AliasSource: Send + Sync {
    /// The concrete indexes selected by a deployment-wide request.
    ///
    /// # Errors
    ///
    /// The catalog is unavailable, too large, or unreadable.
    #[cfg(feature = "coordinator")]
    fn deployment_indexes(
        &self,
        _include_hidden: bool,
        _budget: &MemoryBudget,
    ) -> Result<Vec<String>, RestError> {
        Err(RestError::illegal_argument(
            "this node has no deployment index catalog",
        ))
    }

    /// The indexes `name` stands for, in order, when it is an alias; `None`
    /// when it is not one.
    ///
    /// # Errors
    ///
    /// The REST error of a failed register read.
    fn members(&self, name: &str, buf: &mut [u8]) -> Result<Option<Vec<String>>, RestError>;
}

/// The alias registers of a descriptor store.
pub struct RegistryAliases {
    descriptors: DescriptorStore,
    #[cfg(feature = "coordinator")]
    catalog_buffer_bytes: usize,
}

impl RegistryAliases {
    /// Aliases read from `descriptors`.
    pub fn new(descriptors: DescriptorStore) -> Self {
        Self {
            descriptors,
            #[cfg(feature = "coordinator")]
            catalog_buffer_bytes: 1 << 20,
        }
    }

    #[cfg(feature = "coordinator")]
    fn with_catalog_buffer(mut self, buffer_bytes: usize) -> Self {
        self.catalog_buffer_bytes = buffer_bytes;
        self
    }
}

impl AliasSource for RegistryAliases {
    #[cfg(feature = "coordinator")]
    fn deployment_indexes(
        &self,
        include_hidden: bool,
        budget: &MemoryBudget,
    ) -> Result<Vec<String>, RestError> {
        catalog::read(
            &self.descriptors,
            self.catalog_buffer_bytes,
            include_hidden,
            budget,
        )
    }

    fn members(&self, name: &str, buf: &mut [u8]) -> Result<Option<Vec<String>>, RestError> {
        let resolved = self.descriptors.resolve(name, buf).map_err(|e| {
            RestError::exception(
                // ALLOC: error path; one message.
                500,
                Exception::new("exception", e.to_string()),
            )
        })?;
        Ok(match resolved.target {
            // ALLOC: one name a member, bounded by the record.
            Target::Alias(alias) => Some(alias.indices.iter().map(|i| i.to_string()).collect()),
            _ => None,
        })
    }
}

/// The maximum number of descriptor candidates an unscoped count lists.
#[cfg(feature = "coordinator")]
pub(super) const GLOBAL_COUNT_CANDIDATES: usize = 256;

#[cfg(feature = "coordinator")]
#[path = "search_alias/catalog.rs"]
mod catalog;
#[cfg(feature = "coordinator")]
#[path = "search_alias/descriptor_reads.rs"]
mod descriptor_reads;

#[cfg(feature = "coordinator")]
#[path = "search_alias/visibility.rs"]
mod visibility;

/// The bytes one alias read may take.
const READ_BYTES: usize = 64 << 10;

impl<S: BlobStore + 'static> SearchService<S> {
    /// Installs where the members of an alias are read. False when one is
    /// installed already.
    pub fn set_aliases(&self, source: Arc<dyn AliasSource>) -> bool {
        self.aliases.set(source).is_ok()
    }

    /// The indexes `name` stands for when it is an alias; `None` when it is
    /// an index, no alias, or no source is installed.
    pub(super) fn alias_members(&self, name: &str) -> Result<Option<Vec<String>>, RestError> {
        let Some(source) = self.aliases.get() else {
            return Ok(None);
        };
        // The open a search makes next; an index that opens is never an alias.
        match self.open_shard(name, 0, false) {
            Err(Answer::Search(e)) if e.status == 404 => {}
            _ => return Ok(None),
        }
        let _grant = self
            .budget
            .try_reserve(Pool::RequestBodies, READ_BYTES)
            .map_err(|_| RestError::illegal_argument("the request-body pool is full"))?;
        // ALLOC: one buffer an alias read, READ_BYTES, reserved above.
        let mut buf = vec![0u8; READ_BYTES];
        source.members(name, &mut buf)
    }
}

/// Installs the alias source over the configured register root.
///
/// # Errors
///
/// The store's refusal of the base.
#[cfg(feature = "writer")]
pub(crate) fn install<S: BlobStore + 'static>(
    search: &SearchService<S>,
    store: &Arc<dyn BlobStore>,
    config: &crate::assemble_config::Config,
) -> Result<(), String> {
    let descriptors = DescriptorStore::new(Arc::clone(store), &config.base, config.delete_mode)
        .map_err(|e| e.to_string())?;
    let aliases = RegistryAliases::new(descriptors);
    #[cfg(feature = "coordinator")]
    let aliases = aliases.with_catalog_buffer(config.pit_buffer_bytes);
    search.set_aliases(Arc::new(aliases));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_blob::Emulator;
    use oss_format::{AliasRecord, IndexRecord};
    use oss_meta::{AliasClock, AliasMutations, DeleteMode};

    #[test]
    fn the_registry_reads_an_alias_and_knows_an_index_is_none() {
        let store = Arc::new(Emulator::new(1 << 24, 3)) as Arc<dyn BlobStore>;
        let descriptors = DescriptorStore::new(store, "", DeleteMode::Conditional).expect("names");
        let mut buf = vec![0u8; 1 << 16];
        for name in ["a", "b"] {
            descriptors
                .create(&IndexRecord::new(name, "u", 1), 1, &mut buf)
                .expect("created");
        }
        let now = || 1_000;
        let pause = |_: std::time::Duration| {};
        let mut mutations = AliasMutations::new(
            &descriptors,
            AliasClock {
                now_millis: &now,
                pause: &pause,
            },
            30_000,
            1 << 16,
        );
        mutations
            .create_alias(&AliasRecord::new("one", &["a"]))
            .expect("one");
        mutations
            .create_alias(&AliasRecord::new("two", &["a", "b"]))
            .expect("two");
        let aliases = RegistryAliases::new(descriptors);
        let mut members = |name: &str| aliases.members(name, &mut buf).expect("reads");
        assert_eq!(members("one"), Some(vec!["a".to_owned()]));
        assert_eq!(members("two"), Some(vec!["a".to_owned(), "b".to_owned()]));
        assert_eq!(members("a"), None, "an index is no alias");
        assert_eq!(members("absent"), None);
    }

    #[cfg(feature = "coordinator")]
    fn catalog_budget() -> MemoryBudget {
        let bytes = 102 << 20;
        let config = oss_mem::BudgetConfig::new(bytes)
            .with_pool(Pool::RequestBodies, bytes)
            .expect("pool");
        MemoryBudget::new(&config)
    }

    #[cfg(feature = "coordinator")]
    #[test]
    fn deployment_count_selects_hidden_indices_and_deduplicates_stream_members() {
        let store = Arc::new(Emulator::new(1 << 24, 7));
        let descriptors =
            DescriptorStore::new(store.clone(), "", DeleteMode::Conditional).expect("names");
        let mut buf = vec![0; 1 << 20];
        let large = format!(
            r#"{{"_meta":{{"padding":"{}"}},"properties":{{}}}}"#,
            "x".repeat(70 << 10)
        );
        for (name, settings) in [
            ("visible", br#"{}"#.as_slice()),
            ("flat-hidden", br#"{"index.hidden":"true"}"#.as_slice()),
            ("nested-hidden", br#"{"index":{"hidden":true}}"#.as_slice()),
            (".ds-events-000001", br#"{"index.hidden":true}"#.as_slice()),
        ] {
            let mut record = IndexRecord::new(name, name, 1);
            record.settings = settings;
            if name == "flat-hidden" {
                record.mapping = Some(std::borrow::Cow::Borrowed(&large));
            }
            descriptors.create(&record, 1, &mut buf).expect("index");
        }
        let now = || 5_000;
        let pause = |_| {};
        let mut writer = AliasMutations::new(
            &descriptors,
            AliasClock {
                now_millis: &now,
                pause: &pause,
            },
            30_000,
            buf.len(),
        );
        let mut stream = AliasRecord::new("events", &[".ds-events-000001"]);
        stream.data_stream = true;
        stream.generation = 1;
        stream.timestamp_field = Some("@timestamp".into());
        writer.create_alias(&stream).expect("stream");
        writer
            .create_alias(&AliasRecord::new("only-hidden", &["flat-hidden"]))
            .expect("ordinary alias");
        let aliases = RegistryAliases::new(descriptors);
        let listed = || store.meter().count(oss_blob::S3Op::List);
        let before = listed();
        assert_eq!(
            aliases
                .deployment_indexes(false, &catalog_budget())
                .expect("visible and streams"),
            [".ds-events-000001", "visible"],
        );
        assert_eq!(
            aliases
                .deployment_indexes(true, &catalog_budget())
                .expect("all"),
            [
                ".ds-events-000001",
                "flat-hidden",
                "nested-hidden",
                "visible"
            ],
        );
        assert_eq!(listed() - before, 2);
    }

    #[cfg(feature = "coordinator")]
    #[test]
    fn count_catalog_parallelizes_small_records_and_falls_back_for_a_large_register() {
        use std::borrow::Cow;
        use std::time::Duration;

        let bytes = oss_format::MAX_POINT_IN_TIME_BYTES;
        let store = Arc::new(oss_blob::Rounds::new(Emulator::new(32 << 20, 7)));
        let catalog =
            DescriptorStore::new(store.clone(), "", DeleteMode::Conditional).expect("catalog");
        let aliases = RegistryAliases::new(
            DescriptorStore::new(store.clone(), "", DeleteMode::Conditional).expect("reads"),
        )
        .with_catalog_buffer(bytes);
        // ALLOC: production-sized register fixture.
        let mut scratch = vec![0; bytes];
        for name in ["a", "b", "c"] {
            catalog
                .create(&IndexRecord::new(name, name, 1), 1, &mut scratch)
                .expect("index");
        }
        let budget = catalog_budget();
        store.reset(Duration::from_millis(125));
        assert_eq!(
            aliases.deployment_indexes(false, &budget).expect("catalog"),
            ["a", "b", "c"]
        );
        assert_eq!(store.calls().len(), 4, "{}", store.detail());
        assert_eq!(store.depth(), 2, "{}", store.detail());
        assert_eq!(budget.in_use(Pool::RequestBodies), 0);

        store.reset(Duration::ZERO);
        let padding = "x".repeat(14 << 20);
        let mapping = format!(r#"{{"_meta":{{"padding":"{padding}"}},"properties":{{}}}}"#);
        let mut large = IndexRecord::new("large", "large", 1);
        large.mapping = Some(Cow::Borrowed(&mapping));
        catalog
            .create(&large, 1, &mut scratch)
            .expect("production descriptor");
        let bytes = 70 << 20;
        let config = oss_mem::BudgetConfig::new(bytes)
            .with_pool(Pool::RequestBodies, bytes)
            .expect("fits a single large decode");
        let constrained = MemoryBudget::new(&config);
        store.reset(Duration::ZERO);
        assert_eq!(
            aliases
                .deployment_indexes(false, &constrained)
                .expect("large register fits a single reader"),
            ["a", "b", "c", "large"],
        );
        assert_eq!(store.calls().len(), 5, "{}", store.detail());
        assert_eq!(constrained.in_use(Pool::RequestBodies), 0);
    }

    #[cfg(feature = "coordinator")]
    #[test]
    fn count_catalog_stops_at_the_first_ordered_failure_without_reading_later_batches() {
        use std::time::Duration;

        let store = Arc::new(oss_blob::Rounds::new(Emulator::new(32 << 20, 7)));
        let catalog =
            DescriptorStore::new(store.clone(), "", DeleteMode::Conditional).expect("catalog");
        let aliases = RegistryAliases::new(
            DescriptorStore::new(store.clone(), "", DeleteMode::Conditional).expect("reads"),
        );
        let mut scratch = vec![0; 1 << 16];
        for i in 0..100 {
            if i != 66 {
                let name = format!("i-{i:03}");
                catalog
                    .create(&IndexRecord::new(&name, &name, 1), 1, &mut scratch)
                    .expect("index");
            }
        }
        let corrupt = |name| {
            let key = oss_format::descriptor_key("", name).expect("key");
            assert!(matches!(
                store
                    .create_register(&key, b"{")
                    .expect("seed corrupt register"),
                oss_blob::register::SwapOutcome::Applied(_)
            ));
        };
        corrupt("i-066");
        store.reset(Duration::from_millis(10));
        let error = aliases
            .deployment_indexes(false, &catalog_budget())
            .expect_err("64 index limit");
        assert_eq!(error.status(), 400);
        assert_eq!(store.calls().len(), 81, "{}", store.detail());

        store.reset(Duration::ZERO);
        corrupt("i-005-broken");
        store.reset(Duration::from_millis(10));
        let error = aliases
            .deployment_indexes(false, &catalog_budget())
            .expect_err("first corrupt key");
        assert_eq!(error.status(), 500);
        assert_eq!(store.calls().len(), 17, "{}", store.detail());
    }

    #[cfg(feature = "coordinator")]
    #[test]
    fn deployment_count_caps_raw_catalog_keys_even_when_all_are_tombstones() {
        let store = Arc::new(Emulator::new(16 << 20, 7));
        let descriptors =
            DescriptorStore::new(store.clone(), "", DeleteMode::Tombstone).expect("names");
        let reads = DescriptorStore::new(store.clone(), "", DeleteMode::Tombstone).expect("reads");
        let aliases = RegistryAliases::new(reads);
        let mut buf = vec![0; 1 << 16];
        let add_tombstone = |i, buf: &mut [u8]| {
            let name = format!("deleted-{i}");
            descriptors
                .create(&IndexRecord::new(&name, &name, 1), 1, buf)
                .expect("created");
            let generation = descriptors.resolve(&name, buf).expect("reads").generation;
            assert!(
                descriptors
                    .delete_if_unchanged(&name, generation, 1_234_567)
                    .expect("deleted")
            );
        };
        for i in 0..GLOBAL_COUNT_CANDIDATES {
            add_tombstone(i, &mut buf);
        }
        let count = |op| store.meter().count(op);
        let before = (count(oss_blob::S3Op::List), count(oss_blob::S3Op::Get));
        assert!(
            aliases
                .deployment_indexes(false, &catalog_budget())
                .expect("fits exactly")
                .is_empty()
        );
        assert_eq!(count(oss_blob::S3Op::List) - before.0, 1);
        assert_eq!(
            count(oss_blob::S3Op::Get) - before.1,
            GLOBAL_COUNT_CANDIDATES as u64
        );

        add_tombstone(GLOBAL_COUNT_CANDIDATES, &mut buf);
        let before = (count(oss_blob::S3Op::List), count(oss_blob::S3Op::Get));
        let error = aliases
            .deployment_indexes(false, &catalog_budget())
            .expect_err("raw page exceeds cap");
        assert_eq!(error.status(), 429);
        assert_eq!(count(oss_blob::S3Op::List) - before.0, 1);
        assert_eq!(count(oss_blob::S3Op::Get) - before.1, 0);
    }
}
