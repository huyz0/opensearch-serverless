//! Search reservations use the final overlay reader, including its documents.

#![cfg(all(feature = "reader", feature = "writer"))]

use lucene_store::ByteBuffersDirectory;
use oss_blob::BlobStore;
use oss_format::WalRecord;
use oss_node::tail_overlay::install;
use oss_reader::commit_push::Stage;
use oss_reader::dsl::parse_chunks;
use oss_reader::overlay::{CommitAccess, Overlay, OverlaySource, Ready, find_copies};
use oss_testkit::TempDir;
use oss_writer::mapping::Mapping;
use std::cell::Cell;
use std::sync::{Arc, Mutex};

#[path = "../overlay_search_rig/mod.rs"]
mod rig;

struct Source(Mutex<Option<Arc<Ready>>>);

impl OverlaySource for Source {
    fn ready(
        &self,
        _: &str,
        _: u32,
        _: &Stage,
        commit: &Arc<dyn CommitAccess>,
        _: u64,
    ) -> Option<Arc<Ready>> {
        let mut built = self.0.lock().unwrap();
        if built.is_none() {
            // ALLOC: 200 fixed-size fixture records, unrelated to vector overlay ingestion.
            let records: Vec<_> = (0..200)
                .map(|i| {
                    WalRecord::index(
                        format!("tail-{i}"),
                        "{\"n\":1}".to_owned(),
                        1000_i64.saturating_add(i),
                        1,
                        1001_i64.saturating_add(i),
                    )
                })
                .collect();
            let mapping = Mapping::parse(rig::MAPPING.as_bytes()).unwrap();
            let overlay = Overlay::build(&mapping, &records, 0, 4 << 20).unwrap();
            let copies = find_copies(commit.reader(), overlay.ids()).unwrap();
            *built = Some(Arc::new(Ready::new(overlay, copies)));
        }
        built.clone()
    }
}

// docs/specs/search-view-admission AC-1. This qualifies reservation order, not vector overlays.
#[test]
fn search_reserves_the_overlay_document_window_before_execution() {
    let root = TempDir::new("search-view-admission");
    let dir = ByteBuffersDirectory::new();
    let fx = rig::fixture(root.path(), &dir, &["published"]);
    let source =
        parse_chunks([br#"{"query":{"match_all":{}},"size":10000,"_source":false}"#.as_slice()])
            .unwrap();
    let published = Cell::new(0);
    fx.service
        .query_shard_reserving("logs", 0, &source, &|bytes| {
            published.set(bytes);
            Ok(())
        })
        .unwrap();
    assert!(install(
        &fx.service,
        true,
        Arc::new(Source(Mutex::new(None)))
    ));
    // Build and warm the separately charged overlay before metering refusal.
    let warmed = fx
        .service
        .query_shard_reserving("logs", 0, &source, &|_| Ok(()))
        .unwrap();
    assert_eq!(warmed.hits.total, 201);
    #[cfg(feature = "coordinator")]
    {
        // A shard preference forces the coordinator path even for one shard.
        let rest = crate::support::request(
            fx.server.local_addr(),
            "POST",
            "/logs/_search?preference=_shards:0",
            Some(br#"{"query":{"match_all":{}},"size":10000,"_source":false}"#),
        );
        assert_eq!(rest.status, 200, "{}", rest.text());
        assert_eq!(rig::total(&rest.text()), 201);
    }
    let counts = rig::counts(&fx.store);
    let bytes = fx.store.store().meter().bytes_read();
    let asked = Cell::new(0);
    let error = fx
        .service
        .query_shard_reserving("logs", 0, &source, &|bytes| {
            asked.set(bytes);
            if bytes > published.get() {
                Err(std::io::Error::other(
                    "overlay exceeds published reservation",
                ))
            } else {
                Ok(())
            }
        })
        .err()
        .expect("overlay window must exceed published window");
    assert_eq!(error.status, 429);
    assert_eq!(error.failure.kind, "circuit_breaking_exception");
    assert!(asked.get() > published.get());
    assert_eq!(rig::counts(&fx.store), counts);
    assert_eq!(fx.store.store().meter().bytes_read(), bytes);
}
