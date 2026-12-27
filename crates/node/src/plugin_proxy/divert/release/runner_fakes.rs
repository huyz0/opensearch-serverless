//! A fake stock cluster and catalog for the runner's tests. A test file
//! under `#[cfg(test)]`.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use oss_blob::Emulator;
use oss_coordinator::indices::create::CreateRequest;
use oss_meta::CreateCheck;

use super::super::java_index::JavaIndex;
use super::super::record;
use super::{Java, Local, Ports, Primary, RELEASE_MARK};
use crate::plugin_proxy::divert::release::record::Step;

/// This cluster's base.
pub const BASE: &str = "own/";

/// The released index as Java holds it before the release.
pub fn index() -> JavaIndex {
    let settings = [
        ("index.uuid", "U"),
        ("index.number_of_shards", "2"),
        ("index.number_of_replicas", "0"),
        (
            "index.routing.allocation.require.oss_storage_hybrid",
            "true",
        ),
        ("index.routing.allocation.exclude.oss_settings_record", "r1"),
    ];
    JavaIndex {
        uuid: "U".to_owned(),
        open: true,
        shards: 2,
        routing_shards: 1024,
        versions: [1, 1, 1],
        mapping: Some(r#"{"properties":{}}"#.to_owned()),
        settings: settings
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
        aliases: Vec::new(),
        write_block: false,
    }
}

/// A change Java makes to the index as it blocks it.
pub type OnBlock = Box<dyn Fn(&mut JavaIndex) + Send>;

/// A stock cluster holding one index.
#[derive(Default)]
pub struct FakeJava {
    pub index: Mutex<Option<JavaIndex>>,
    pub calls: Mutex<Vec<String>>,
    pub refusals: Mutex<Vec<String>>,
    pub primaries: Mutex<Vec<Primary>>,
    pub fail_mark: AtomicBool,
    /// Applied to the index when the block is set.
    pub on_block: Mutex<Option<OnBlock>>,
}

impl FakeJava {
    pub fn new() -> Self {
        let java = Self::default();
        *java.index.lock().expect("lock") = Some(index());
        *java.primaries.lock().expect("lock") = vec![
            Primary {
                started: true,
                docs: Some(3),
            },
            Primary {
                started: true,
                docs: Some(0),
            },
        ];
        java
    }

    pub fn marked(&self) -> Option<String> {
        self.with(|i| i.setting(RELEASE_MARK).map(str::to_owned))
    }

    pub fn blocked(&self) -> bool {
        self.with(|i| Some(i.write_block)).unwrap_or(false)
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("lock").clone()
    }

    fn with<T>(&self, f: impl FnOnce(&JavaIndex) -> Option<T>) -> Option<T> {
        self.index.lock().expect("lock").as_ref().and_then(f)
    }

    fn call(&self, what: String) {
        self.calls.lock().expect("lock").push(what);
    }

    /// Moves the index's settings version, as any settings change does.
    fn moved(index: &mut JavaIndex) {
        index.versions[1] = index.versions[1].saturating_add(1);
    }
}

impl Java for FakeJava {
    fn look(&self) -> Result<Option<JavaIndex>, String> {
        self.call("look".into());
        Ok(self.index.lock().expect("lock").clone())
    }

    fn mark(&self, value: Option<&str>) -> Result<(), String> {
        self.call(format!("mark {}", value.unwrap_or("-")));
        if self.fail_mark.load(Ordering::Relaxed) {
            return Err("not acknowledged".into());
        }
        if let Some(index) = self.index.lock().expect("lock").as_mut() {
            index.settings.retain(|(k, _)| k != RELEASE_MARK);
            if let Some(value) = value {
                index.settings.push((RELEASE_MARK.into(), value.into()));
            }
            Self::moved(index);
        }
        Ok(())
    }

    fn block(&self) -> Result<(), String> {
        self.call("block".into());
        let mut index = self.index.lock().expect("lock");
        let index = index.as_mut().ok_or("gone")?;
        // Java skips an index already blocked and says no shard
        // acknowledged.
        if index.write_block {
            return Err("shards_acknowledged: false".into());
        }
        index.write_block = true;
        index
            .settings
            .push(("index.blocks.write".into(), "true".into()));
        Self::moved(index);
        if let Some(f) = self.on_block.lock().expect("lock").as_ref() {
            f(index);
        }
        Ok(())
    }

    fn unblock(&self) -> Result<(), String> {
        self.call("unblock".into());
        if let Some(index) = self.index.lock().expect("lock").as_mut() {
            index.write_block = false;
            index.settings.retain(|(k, _)| k != "index.blocks.write");
            Self::moved(index);
        }
        Ok(())
    }

    fn primaries(&self) -> Result<Vec<Primary>, String> {
        self.call("primaries".into());
        Ok(self.primaries.lock().expect("lock").clone())
    }

    fn refusals(&self) -> Result<Vec<String>, String> {
        self.call("refusals".into());
        Ok(self.refusals.lock().expect("lock").clone())
    }
}

/// This cluster's catalog and target shards.
#[derive(Default)]
pub struct FakeLocal {
    /// The uuid the catalog holds the name under.
    pub holds: RefCell<Option<String>>,
    /// Shards the stock base never published.
    pub unpublished: RefCell<Vec<u32>>,
    /// Shards whose manifest is here.
    pub manifests: RefCell<Vec<u32>>,
    /// Each copy: the shard and the landed count the record held then.
    pub copied: RefCell<Vec<(u32, u32)>>,
    pub created: RefCell<Vec<(String, bool)>>,
    pub reclaimed: RefCell<Vec<u32>>,
    pub refuse_dry: RefCell<Option<String>>,
    /// Whether a copy finds its cancel already asked.
    pub cancelled: RefCell<Vec<bool>>,
    /// The store holding the release's record.
    pub store: Option<Arc<Emulator>>,
}

impl Local for FakeLocal {
    fn record(&self, stock_base: &str, id: Option<&str>) -> Result<Vec<(String, String)>, String> {
        assert_eq!(stock_base, "stock/");
        assert_eq!(id, Some("r1"));
        Ok(vec![("index.serverless.refresh".into(), "1s".into())])
    }

    fn holds(&self, _name: &str) -> Result<Option<String>, String> {
        Ok(self.holds.borrow().clone())
    }

    fn create(
        &self,
        name: &str,
        _request: CreateRequest,
        uuid: &str,
        check: &dyn CreateCheck,
        dry: bool,
    ) -> Result<(), String> {
        assert_eq!(uuid, "U");
        if dry {
            if let Some(why) = self.refuse_dry.borrow().clone() {
                return Err(why);
            }
        } else {
            check.check(name).map_err(|e| e.to_string())?;
            *self.holds.borrow_mut() = Some(uuid.into());
        }
        self.created.borrow_mut().push((name.into(), dry));
        Ok(())
    }

    fn copy(
        &self,
        stock_base: &str,
        (name, uuid, shard): (&str, &str, u32),
        cancel: &dyn Fn() -> bool,
    ) -> Result<bool, String> {
        assert_eq!((stock_base, name, uuid), ("stock/", "logs", "U"));
        let landed = self
            .store
            .as_ref()
            .and_then(|store| record::read(store.as_ref(), BASE, name).ok().flatten())
            .filter(|r| r.step == Step::Blocked)
            .map_or(u32::MAX, |r| r.landed);
        self.copied.borrow_mut().push((shard, landed));
        self.cancelled.borrow_mut().push(cancel());
        let published = !self.unpublished.borrow().contains(&shard);
        if published {
            self.manifests.borrow_mut().push(shard);
        }
        Ok(published)
    }

    fn left_over(&self, name: &str, uuid: &str, shards: u32) -> Result<bool, String> {
        assert_eq!((name, uuid), ("logs", "U"));
        Ok(self.manifests.borrow().iter().any(|s| *s < shards))
    }

    fn reclaim(&self, (name, uuid, shard): (&str, &str, u32)) -> Result<(), String> {
        assert_eq!((name, uuid), ("logs", "U"));
        self.manifests.borrow_mut().retain(|s| *s != shard);
        self.reclaimed.borrow_mut().push(shard);
        Ok(())
    }
}

/// A stock cluster, a catalog and a store with a clock.
pub struct Rig {
    pub java: FakeJava,
    pub local: FakeLocal,
    pub store: Arc<Emulator>,
    pub clock: Cell<u64>,
}

impl Rig {
    pub fn new() -> Self {
        let store = Arc::new(Emulator::new(1 << 20, 3));
        Self {
            java: FakeJava::new(),
            local: FakeLocal {
                store: Some(Arc::clone(&store)),
                ..FakeLocal::default()
            },
            store,
            clock: Cell::new(1_000),
        }
    }

    pub fn ports<'a>(&'a self, now: &'a dyn Fn() -> u64) -> Ports<'a> {
        Ports {
            java: &self.java,
            local: &self.local,
            store: self.store.as_ref(),
            base: BASE,
            now,
            claim_millis: 60_000,
        }
    }

    pub fn record(&self) -> Option<record::Record> {
        record::read(self.store.as_ref(), BASE, "logs").expect("reads")
    }
}
