//! The recorded fixtures and the registry the fixture tests decode with,
//! the shipped one (`src/customs/`).

use std::fs;
use std::path::{Path, PathBuf};

use oss_stock_cluster_state::CustomRegistry;

/// The recorded sets: one node, and three nodes with started, relocating
/// and failed shards and a rollover (`tests/fixtures/README.md`).
pub const SETS: [&str; 2] = ["single-node", "three-nodes"];

/// The directory of one recorded set of 3.10.0 states and diffs.
pub fn dir(set: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/3.10.0")
        .join(set)
}

/// One recorded file of `set`, by its stem (`state-3`, `diff-2-3`).
#[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
pub fn read(set: &str, stem: &str) -> Vec<u8> {
    fs::read(dir(set).join(format!("{stem}.bin"))).unwrap()
}

/// Every file of `set` whose name starts with `prefix`, by stem, sorted.
pub fn recorded(set: &str, prefix: &str) -> Vec<(String, Vec<u8>)> {
    let mut stems: Vec<String> = fs::read_dir(dir(set))
        .unwrap()
        .map(|e| {
            e.unwrap()
                .path()
                .file_stem()
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned()
        })
        .filter(|stem| stem.starts_with(prefix))
        .collect();
    stems.sort();
    stems
        .into_iter()
        .map(|stem| {
            let bytes = read(set, &stem);
            (stem, bytes)
        })
        .collect()
}

/// Every file of every set whose name starts with `prefix`, named
/// `<set>/<stem>`.
pub fn recorded_all(prefix: &str) -> Vec<(String, Vec<u8>)> {
    SETS.iter()
        .flat_map(|set| {
            recorded(set, prefix)
                .into_iter()
                .map(move |(stem, bytes)| (format!("{set}/{stem}"), bytes))
        })
        .collect()
}

/// The registry a node decodes with: the recorded states carry customs
/// it decodes (the index graveyard in every one).
pub fn registry() -> CustomRegistry {
    oss_stock_cluster_state::customs::registry()
}
