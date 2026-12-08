//! How the page cache holds the files it reads whole
//! (docs/specs/page-cache-file-limits). Cluster settings read once at start.

use oss_types::settings::{BoolSetting, LongSetting, Scope, Setting};

/// `serverless.page_cache.heap_bytes` (`OSS_PAGE_CACHE_HEAP_BYTES`): the most
/// bytes of files the page cache holds whole on the heap at once. 0, the
/// default, leaves the engine's default (unbounded); otherwise at least 16 MiB.
pub const HEAP_BYTES: LongSetting = LongSetting::new(
    "serverless.page_cache.heap_bytes",
    0,
    0,
    1 << 50,
    Scope::Node,
    "The most bytes of files the page cache holds whole on the heap at once; a file past it fails to open. 0 is unbounded, otherwise at least 16 MiB. Read at node start.",
);

/// `serverless.page_cache.spill_bytes` (`OSS_PAGE_CACHE_SPILL_BYTES`): with the
/// disk tier, the most bytes of files streamed to local disk when demand
/// paging is unavailable that may be open at once. 0 is unbounded. A node
/// without the tier ignores it.
pub const SPILL_BYTES: LongSetting = LongSetting::new(
    "serverless.page_cache.spill_bytes",
    0,
    0,
    1 << 50,
    Scope::Node,
    "The most bytes of files read through to local disk that may be open at once, on a node with a disk tier; 0 is unbounded. Read at node start.",
);

/// `serverless.page_cache.demand_paging` (`OSS_PAGE_CACHE_DEMAND_PAGING`):
/// whether files may be demand-filled through `userfaultfd`; false reads
/// through.
pub const DEMAND_PAGING: BoolSetting = BoolSetting::new(
    "serverless.page_cache.demand_paging",
    true,
    Scope::Node,
    "Whether the page cache fills files on demand through userfaultfd; false reads them through instead. Read at node start.",
);

/// `serverless.page_cache.max_inflight_bytes` (`OSS_PAGE_CACHE_MAX_INFLIGHT_BYTES`):
/// the most bytes of ranged object-store requests the page cache holds in
/// flight at once, the heap its fetching may use. 0, the default, leaves the
/// engine's 512 MiB; otherwise at least one request (8 MiB) and at most the
/// `page_cache` memory pool.
pub const MAX_INFLIGHT_BYTES: LongSetting = LongSetting::new(
    "serverless.page_cache.max_inflight_bytes",
    0,
    0,
    1 << 50,
    Scope::Node,
    "The most bytes of ranged object-store requests the page cache holds in flight at once; 0 is the engine's 512 MiB, otherwise at least 8 MiB and at most the page_cache pool. Changes request latency and heap, not the number of requests. Read at node start.",
);

/// `serverless.page_cache.disk_hnsw_spill_bytes`
/// (`OSS_DISK_HNSW_SPILL_BYTES`): the local-disk quota shared by the open
/// shards of a node for the code and node files of Disk HNSW fields. 0, the
/// default, leaves Disk HNSW search off; a positive value needs the disk tier
/// and a Unix host.
pub const DISK_HNSW_SPILL_BYTES: LongSetting = LongSetting::new(
    "serverless.page_cache.disk_hnsw_spill_bytes",
    0,
    0,
    1 << 50,
    Scope::Node,
    "The local-disk bytes a node may stage for Disk HNSW fields, shared by its open shards and on top of the page cache; 0 turns Disk HNSW search off. Needs the disk tier and a Unix host. Read at node start.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    HEAP_BYTES.setting(),
    SPILL_BYTES.setting(),
    DEMAND_PAGING.setting(),
    DISK_HNSW_SPILL_BYTES.setting(),
    MAX_INFLIGHT_BYTES.setting(),
];
