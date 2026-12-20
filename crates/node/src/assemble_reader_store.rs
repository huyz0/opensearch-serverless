//! The store the reader's page-cache misses go through.

use std::sync::Arc;

use oss_blob::{BlobStore, GetHedge, HedgedGets, Shared};
use oss_mem::MemoryBudget;

use crate::assemble::AssembleError;
use crate::local_copy::LocalCopies;

/// Buffers the store's bodies stream through, a node's worth.
pub(crate) const STORE_BUFFERS: usize = 16;

/// The store the reader's ranged GETs, the page cache's misses, go through,
/// and the hedge that steers it (off until the cluster settings say so). The
/// writer's and the janitor's calls use `store` itself.
pub(crate) fn reader_store(
    store: &Arc<dyn BlobStore>,
    budget: &MemoryBudget,
) -> (Arc<dyn BlobStore>, Arc<GetHedge>) {
    let hedge = Arc::new(GetHedge::new());
    let hedged = HedgedGets::new(
        Arc::new(Shared::new(Arc::clone(store))),
        Arc::clone(&hedge),
        budget.clone(),
    );
    (Arc::new(hedged), hedge)
}

/// The reader's store and the local copies it reads through, if any.
pub(crate) type WithCopies = (Arc<dyn BlobStore>, Option<Arc<LocalCopies>>);

/// The reader's store over `reader` and the local copies `config` asks
/// for: `reader` alone when it asks for none, else `reader` with ranges
/// inside held extents read from disk, the copies reading from `store`.
///
/// # Errors
///
/// [`AssembleError::Store`] when the copy directory cannot be opened or
/// `budget` cannot hold the extent index.
pub(crate) fn local_copies(
    config: &crate::assemble::Config,
    store: &Arc<dyn BlobStore>,
    reader: Arc<dyn BlobStore>,
    budget: &MemoryBudget,
) -> Result<WithCopies, AssembleError> {
    let Some(settings) = &config.local_copy else {
        return Ok((reader, None));
    };
    let copies =
        LocalCopies::start(settings, Arc::clone(store), budget).map_err(AssembleError::Store)?;
    Ok((copies.reader_store(reader), Some(copies)))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use oss_blob::emulator::hold::Release;
    use oss_blob::{ByteRange, Emulator, S3Op, SliceSource};
    use oss_mem::{BudgetConfig, Pool};

    use super::*;

    #[test]
    fn the_readers_store_hedges_a_slow_ranged_get_when_the_hedge_is_on() {
        let emulator = Arc::new(Emulator::new(1 << 20, 1));
        emulator
            .put("k", &mut SliceSource::new(&[7u8; 64]), &mut [0u8; 16])
            .expect("stored");
        let config = BudgetConfig::new(1 << 20)
            .with_pool(Pool::Transport, 1 << 20)
            .expect("fits");
        let (store, hedge) = reader_store(
            &(Arc::clone(&emulator) as Arc<dyn BlobStore>),
            &MemoryBudget::new(&config),
        );
        let range = ByteRange::From { start: 0, len: 8 };
        let read = |store: &Arc<dyn BlobStore>| {
            let mut got = 0usize;
            store
                .get("k", range, &mut [0u8; 16], &mut |c: &[u8]| {
                    got += c.len();
                    Ok(())
                })
                .map(|_| got)
        };
        assert_eq!(read(&store), Ok(8));
        assert_eq!(hedge.stats().hedged, 0, "off until the settings say so");
        let on = BTreeMap::from([
            (
                "serverless.store.get_hedge.enabled".to_owned(),
                "true".to_owned(),
            ),
            (
                "serverless.store.get_hedge.after_millis".to_owned(),
                "10".to_owned(),
            ),
        ]);
        hedge.apply(&on).expect("valid");
        let held = emulator.hold_next(S3Op::GetRange, 1);
        assert_eq!(read(&store), Ok(8));
        assert_eq!(hedge.stats().sent, 1);
        assert!(held[0].wait_arrived(Duration::from_secs(5)));
        held[0].release(Release::Land);
    }

    // docs/specs/local-copy-wiring AC-1
    #[test]
    fn the_reader_store_is_unchanged_without_local_copies_and_wrapped_with_them() {
        let emulator: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let mut config = crate::assemble::Config::new("", "node-1", [0; 6]);
        let budget = MemoryBudget::new(
            &BudgetConfig::new(1 << 20)
                .with_pool(Pool::OpenIndexes, 1 << 20)
                .expect("fits"),
        );
        let (store, copies) =
            local_copies(&config, &emulator, Arc::clone(&emulator), &budget).expect("off");
        assert!(Arc::ptr_eq(&store, &emulator) && copies.is_none());
        let dir = oss_testkit::TempDir::new("assemble-local-copy");
        config.local_copy = Some(crate::local_copy::Settings {
            dir: dir.path().to_path_buf(),
            bytes: 1 << 20,
            max_extents: 10,
            bytes_per_second: 1 << 20,
            confirm: None,
            confirm_bulk: None,
        });
        let (store, copies) =
            local_copies(&config, &emulator, Arc::clone(&emulator), &budget).expect("on");
        assert!(!Arc::ptr_eq(&store, &emulator) && copies.is_some());
        drop(copies);
        // An index the pool cannot hold is refused at start.
        config.local_copy.as_mut().expect("set").max_extents = 1 << 20;
        assert!(matches!(
            local_copies(&config, &emulator, Arc::clone(&emulator), &budget),
            Err(AssembleError::Store(_))
        ));
        config.local_copy.as_mut().expect("set").max_extents = 10;
        let file = dir.path().join("a-file");
        std::fs::write(&file, b"x").expect("write");
        config.local_copy.as_mut().expect("set").dir = file;
        assert!(matches!(
            local_copies(&config, &emulator, Arc::clone(&emulator), &budget),
            Err(AssembleError::Store(_))
        ));
    }
}
