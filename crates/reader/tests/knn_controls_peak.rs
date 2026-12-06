//! Candidate scratch stays within its reserved query heap in a plain child.
//! Fixture construction and libtest monitor bookkeeping stay outside that cap.

use std::sync::Arc;
#[path = "knn_controls_fixture/mod.rs"]
mod fixture;

use lucene_codecs::field_infos::VectorSimilarityFunction;
use oss_blob::{FsStore, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::TempDir;
use oss_testkit::index::{Spec, blobs};

const CHILD_ROOT: &str = "KNN_CONTROLS_PEAK_ROOT";

fn store(root: &std::path::Path) -> Arc<PooledStore<FsStore>> {
    let budget = MemoryBudget::new(
        &BudgetConfig::new(16 << 20)
            .with_pool(Pool::Transport, 16 << 20)
            .expect("fits"),
    );
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 16).expect("buffers");
    Arc::new(PooledStore::new(FsStore::new(root).expect("fs"), buffers))
}

#[test]
#[ignore = "slow"]
fn the_candidate_limit_fits_the_bytes_reserved_before_search() {
    let executable = std::env::current_exe().expect("test executable");
    let profile = executable
        .parent()
        .and_then(std::path::Path::parent)
        .expect("profile directory");
    let helper = profile.join("examples").join(format!(
        "knn_controls_memory{}",
        std::env::consts::EXE_SUFFIX
    ));
    assert!(
        helper.is_file(),
        "build the knn_controls_memory example in this profile first"
    );
    for small in [false, true] {
        let dir = TempDir::new("knn-controls-peak");
        let store = store(dir.path());
        let mut spec = Spec::new("kn", if small { 32 } else { 30000 })
            .segments_of(if small { 32 } else { 15000 })
            .with_vectors(VectorSimilarityFunction::Euclidean)
            .with_vector_dimension(if small { 8 } else { 32 });
        if small {
            spec = spec.with_vector_graph(512, 32);
            spec.compound = false;
        } else {
            spec = spec.with_vector_graph(2, 4);
        }
        let mut files = blobs("", &spec);
        if small {
            fixture::force_graph(&mut files, &spec);
        }
        for (key, bytes) in files {
            store.put(&key, &mut SliceSource::new(&bytes)).unwrap();
        }
        let mut command = std::process::Command::new(&helper);
        command.env(CHILD_ROOT, dir.path());
        if small {
            command.env("KNN_CONTROLS_SMALL_GRAPH", "1");
        }
        let output = command.output().expect("measure process");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{text}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            text.matches("KNN_PEAK_VERIFIED").count(),
            if small { 4 } else { 2 },
            "measurement did not execute: {text}"
        );
        assert!(
            text.contains("hybrid=false") && text.contains("hybrid=true"),
            "{text}"
        );
        print!("{text}");
    }
}
