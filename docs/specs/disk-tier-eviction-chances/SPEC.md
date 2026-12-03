# Disk-tier eviction chances

## Serves

[node-page-cache-disk](../node-page-cache-disk/SPEC.md): the disk tier's CLOCK evicts a page read twice and a page read once alike after one pass, so a large scan pushes out the pages a hot query reads. lucene-rust's `PageCacheConfig::eviction_chances` (default 1, the plain CLOCK) lets a page read more than once survive up to that many more passes.

## Change

`OSS_PAGE_CACHE_EVICTION_CHANCES` (node scope, read at boot, 1 to 7, default 1) is passed to the page cache when the disk tier is built. It has no effect without `OSS_PAGE_CACHE_DIR`. The setting is read at start because the tier is built once.

## Acceptance criteria

- AC-1: the setting defaults to 1 and is refused outside 1 to 7 or when not a number.
- AC-2: the page cache the node builds carries the configured value; with the default it is the plain CLOCK.

## S3 request budget

None: it changes which pages the local disk tier keeps. A higher value can keep stale-by-use pages longer and so evict newly read ones sooner; the downside is a scan-heavy node with a small tier, so the default stays 1 until a measured gain on search p99 and store GETs is in VERIFIED.md.

## Switch

`OSS_PAGE_CACHE_EVICTION_CHANCES`, default 1.
