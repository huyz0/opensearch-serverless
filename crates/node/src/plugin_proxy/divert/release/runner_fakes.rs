//! A fake stock cluster and catalog for the runner's tests. A test file
//! under `#[cfg(test)]`.

use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_blob::Emulator;
use oss_coordinator::indices::create::CreateRequest;
use oss_meta::CreateCheck;

use super::super::java_index::JavaIndex;
use super::super::record;
use super::{Java, Local, Ports, Primary, RELEASE_MARK};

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
                docs: 3,
            },
            Primary {
                started: true,
                docs: 0,
            },
        ];
        java
    }

    pub fn marked(&self) -> Option<String> {
        self.index
            .lock()
            .expect("lock")
            .as_ref()
            .and_then(|i| i.setting(RELEASE_MARK).map(str::to_owned))
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("lock").clone()
    }
}

impl Java for FakeJava {
    fn look(&self) -> Result<Option<JavaIndex>, String> {
        self.calls.lock().expect("lock").push("look".into());
        Ok(self.index.lock().expect("lock").clone())
    }

    fn mark(&self, value: Option<&str>) -> Result<(), String> {
        self.calls
            .lock()
            .expect("lock")
            .push(format!("mark {}", value.unwrap_or("-")));
        if self.fail_mark.load(Ordering::Relaxed) {
            return Err("not acknowledged".into());
        }
        if let Some(index) = self.index.lock().expect("lock").as_mut() {
            index.settings.retain(|(k, _)| k != RELEASE_MARK);
            if let Some(value) = value {
                index.settings.push((RELEASE_MARK.into(), value.into()));
            }
            index.versions[1] = index.versions[1].saturating_add(1);
        }
        Ok(())
    }

    fn block(&self) -> Result<(), String> {
        self.calls.lock().expect("lock").push("block".into());
        let mut index = self.index.lock().expect("lock");
        let index = index.as_mut().ok_or("gone")?;
        index.write_block = true;
        index
            .settings
            .push(("index.blocks.write".into(), "true".into()));
        index.versions[1] = index.versions[1].saturating_add(1);
        if let Some(f) = self.on_block.lock().expect("lock").as_ref() {
            f(index);
        }
        Ok(())
    }

    fn primaries(&self) -> Result<Vec<Primary>, String> {
        self.calls.lock().expect("lock").push("primaries".into());
        Ok(self.primaries.lock().expect("lock").clone())
    }

    fn refusals(&self) -> Result<Vec<String>, String> {
        self.calls.lock().expect("lock").push("refusals".into());
        Ok(self.refusals.lock().expect("lock").clone())
    }
}

#[derive(Default)]
pub struct FakeLocal {
    pub holds: Cell<bool>,
    /// Shards the stock base never published.
    pub unpublished: RefCell<Vec<u32>>,
    pub copied: RefCell<Vec<u32>>,
    pub created: RefCell<Vec<(String, bool)>>,
    pub reclaimed: RefCell<Vec<(String, u32)>>,
    pub refuse_dry: RefCell<Option<String>>,
}

impl Local for FakeLocal {
    fn record(&self, stock_base: &str, id: Option<&str>) -> Result<Vec<(String, String)>, String> {
        assert_eq!(stock_base, "stock/");
        assert_eq!(id, Some("r1"));
        Ok(vec![("index.serverless.refresh".into(), "1s".into())])
    }

    fn holds(&self, _name: &str) -> Result<bool, String> {
        Ok(self.holds.get())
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
            self.holds.set(true);
        }
        self.created.borrow_mut().push((name.into(), dry));
        Ok(())
    }

    fn copy(
        &self,
        stock_base: &str,
        (name, uuid, shard): (&str, &str, u32),
    ) -> Result<bool, String> {
        assert_eq!((stock_base, name, uuid), ("stock/", "logs", "U"));
        self.copied.borrow_mut().push(shard);
        Ok(!self.unpublished.borrow().contains(&shard))
    }

    fn reclaim(&self, name: &str, uuid: &str, shards: u32) -> Result<(), String> {
        assert_eq!(uuid, "U");
        self.reclaimed.borrow_mut().push((name.into(), shards));
        Ok(())
    }
}

pub struct Rig {
    pub java: FakeJava,
    pub local: FakeLocal,
    pub store: Emulator,
    pub clock: Cell<u64>,
}

impl Rig {
    pub fn new() -> Self {
        Self {
            java: FakeJava::new(),
            local: FakeLocal::default(),
            store: Emulator::new(1 << 20, 3),
            clock: Cell::new(1_000),
        }
    }

    pub fn ports<'a>(&'a self, now: &'a dyn Fn() -> u64) -> Ports<'a> {
        Ports {
            java: &self.java,
            local: &self.local,
            store: &self.store,
            base: BASE,
            now,
            claim_millis: 60_000,
        }
    }

    pub fn record(&self) -> Option<record::Record> {
        record::read(&self.store, BASE, "logs").expect("reads")
    }
}
