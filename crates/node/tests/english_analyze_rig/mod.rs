//! An isolated analyze route, with optional native fixture metadata.

use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_node::search::{SearchService, routes};
use oss_rest::{Router, Server, ServerConfig};
use std::{net::TcpListener, sync::Arc};

pub struct Rig {
    pub server: Server,
    pub service: Arc<SearchService<Emulator>>,
    pub store: Arc<PooledStore<Emulator>>,
    // Only the allocator binary inspects the shared request budget.
    #[allow(dead_code)]
    pub budget: MemoryBudget,
}

pub fn rig(settings: Option<&str>, request_bytes: usize) -> Rig {
    rig_with_total(settings, request_bytes, 32 << 20)
}

pub fn rig_with_total(settings: Option<&str>, request_bytes: usize, total_bytes: usize) -> Rig {
    let config = BudgetConfig::new(total_bytes)
        .with_pool(Pool::Transport, 8 << 20)
        .unwrap()
        .with_pool(Pool::OpenIndexes, 8 << 20)
        .unwrap()
        .with_pool(Pool::RequestBodies, request_bytes)
        .unwrap();
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 4).unwrap();
    let store = Arc::new(PooledStore::new(Emulator::new(16 << 20, 1), buffers));
    if let Some(settings) = settings {
        // An empty index isolates analyzer metadata/open cost from segment diagnostics.
        // Nonempty segment-open budgets remain covered by the reader's fixtures.
        let spec = oss_testkit::index::Spec::new("english", 0).with_settings(settings);
        for (key, bytes) in oss_testkit::index::blobs("", &spec) {
            store.put(&key, &mut SliceSource::new(&bytes)).unwrap();
        }
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).unwrap());
    let service = Arc::new(SearchService::new(
        store.clone(),
        cache,
        "",
        "reader",
        &budget,
    ));
    let server = Server::start(
        TcpListener::bind("127.0.0.1:0").unwrap(),
        ServerConfig {
            workers: 1,
            // Keep fixed HTTP buffers inside the 48KiB low-pool fixture,
            // leaving room for standard analysis before English admission.
            max_initial_line: 1024,
            max_header_bytes: 4096,
            write_buffer_size: 4096,
            body_buffers: 1,
            body_buffer_size: 4096,
            search_queue_size: 0,
            ..ServerConfig::default()
        },
        routes(Router::new(), service.clone()).unwrap(),
        &budget,
    )
    .unwrap();
    Rig {
        server,
        service,
        store,
        budget,
    }
}
