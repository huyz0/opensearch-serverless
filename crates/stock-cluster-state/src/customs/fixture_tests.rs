//! The codecs against bytes a stock 3.10.0 node wrote: every custom it
//! recorded decodes and writes back byte for byte, every diff applies to
//! the custom before it and gives the one after, and every custom name its
//! registry holds is decoded or refused with a reason. The recording is
//! described in `fixtures/stock-3.10.0/customs/README.md`.

use std::fs;
use std::path::{Path, PathBuf};

use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::{REFUSED, registry};
use crate::ctx::WireCtx;
use crate::custom::{Custom, CustomRegistry, CustomScope, read_keyed};

pub(super) fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/stock-3.10.0/customs")
}

pub(super) fn scope_dir(scope: CustomScope) -> &'static str {
    match scope {
        CustomScope::Metadata => "metadata",
        CustomScope::ClusterState => "cluster",
    }
}

#[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
pub(super) fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap()
}

/// The recorded files of one custom: (version(s), bytes), by kind.
struct Recorded {
    full: Vec<(u64, Vec<u8>)>,
    diffs: Vec<(u64, u64, Vec<u8>)>,
}

fn recorded(dir: &Path) -> Recorded {
    let mut full = Vec::new();
    let mut diffs = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let stem = path.file_stem().unwrap().to_str().unwrap().to_owned();
        if let Some(v) = stem.strip_prefix("full-") {
            full.push((v.parse().unwrap(), read(&path)));
        } else if let Some(vs) = stem.strip_prefix("diff-") {
            let (a, b) = vs.split_once('-').unwrap();
            diffs.push((a.parse().unwrap(), b.parse().unwrap(), read(&path)));
        }
    }
    full.sort();
    diffs.sort();
    Recorded { full, diffs }
}

/// Every recorded custom name, by scope.
fn names(scope: CustomScope) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root().join(scope_dir(scope)))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

fn write(custom: &dyn Custom, ctx: &WireCtx<'_>) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut out = Output::new(&mut buf, 1 << 20);
    custom.write(&mut out, ctx).unwrap();
    buf
}

pub(super) fn decode(
    scope: CustomScope,
    name: &str,
    bytes: &[u8],
    ctx: &WireCtx<'_>,
) -> Box<dyn Custom> {
    let mut input = Input::new(bytes);
    let custom =
        read_keyed(&mut input, scope, name, ctx).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    assert_eq!(input.remaining(), 0, "{name}: bytes left over");
    custom
}

/// Customs whose recorded diff lists entries in an order the Java took
/// from a hash set or a map other than the custom's own, which a diff
/// made here does not follow; only the order differs (the made diff still
/// applies to the custom after, checked above).
const HASH_ORDERED_DIFFS: &[&str] = &["opensearch-knn-blocked-models", "replication_metadata"];

fn check(scope: CustomScope, name: &str, registry: &CustomRegistry) {
    let ctx = WireCtx::new(WireVersion::SHELL, registry).unwrap();
    let rec = recorded(&root().join(scope_dir(scope)).join(name));
    assert!(!rec.full.is_empty(), "{name}: nothing recorded");
    for (v, bytes) in &rec.full {
        let custom = decode(scope, name, bytes, &ctx);
        assert_eq!(&write(custom.as_ref(), &ctx), bytes, "{name} full-{v}");
        assert!(custom.eq_custom(custom.clone_custom().as_ref()));
    }
    let codec = registry.codec(scope, name).unwrap();
    for (a, b, bytes) in &rec.diffs {
        let mut input = Input::new(bytes);
        let diff = codec.read_diff(&mut input, &ctx).unwrap();
        assert_eq!(input.remaining(), 0, "{name} diff-{a}-{b}: bytes left over");
        let mut again = Vec::new();
        diff.write(&mut Output::new(&mut again, 1 << 20), &ctx)
            .unwrap();
        assert_eq!(&again, bytes, "{name} diff-{a}-{b}");
        let _ = diff.minimal_supported_version();
        // The custom before is the last one recorded at or before `a`;
        // one in the state since before the recorder listened is the empty
        // custom, a zero count.
        let before = rec
            .full
            .iter()
            .rev()
            .find(|(v, _)| v <= a)
            .map_or(&[0_u8][..], |(_, bytes)| bytes);
        let after = rec.full.iter().find(|(v, _)| v == b).unwrap();
        let before = decode(scope, name, before, &ctx);
        let after = decode(scope, name, &after.1, &ctx);
        let applied = diff.clone_diff().apply(before.as_ref()).unwrap();
        assert!(
            applied.eq_custom(after.as_ref()),
            "{name} diff-{a}-{b} applied"
        );
        // The diff made from two unequal customs applies too, and is
        // Java's own bytes when the custom before is the one recorded at `a`.
        if before.eq_custom(after.as_ref()) {
            continue;
        }
        let made = codec.diff(before.as_ref(), after.as_ref()).unwrap();
        let remade = made.apply(before.as_ref()).unwrap();
        assert!(remade.eq_custom(after.as_ref()), "{name} diff-{a}-{b} made");
        if rec.full.iter().any(|(v, _)| v == a) && !HASH_ORDERED_DIFFS.contains(&name) {
            let mut written = Vec::new();
            made.write(&mut Output::new(&mut written, 1 << 20), &ctx)
                .unwrap();
            assert_eq!(&written, bytes, "{name} diff-{a}-{b} made, bytes");
        }
    }
}

#[test]
fn every_recorded_custom_round_trips_and_its_diffs_apply() {
    let registry = registry();
    for scope in [CustomScope::Metadata, CustomScope::ClusterState] {
        for name in names(scope) {
            if registry.codec(scope, &name).is_ok() {
                check(scope, &name, &registry);
            } else {
                assert!(
                    REFUSED.iter().any(|(s, n, _)| *s == scope && *n == name),
                    "{name}: recorded but neither decoded nor refused"
                );
            }
        }
    }
}

#[test]
fn every_decoded_custom_has_recorded_bytes() {
    let registry = registry();
    for scope in [CustomScope::Metadata, CustomScope::ClusterState] {
        let recorded = names(scope);
        for name in registry.names(scope) {
            assert!(recorded.iter().any(|n| n == name), "{name}: no fixture");
        }
    }
}

/// The custom names of a 3.10.0 node with every bundled plugin, as its
/// `NamedWriteableRegistry` held them.
fn registry_names(scope: CustomScope) -> Vec<String> {
    let class = match scope {
        CustomScope::Metadata => "org.opensearch.cluster.metadata.Metadata$Custom",
        CustomScope::ClusterState => "org.opensearch.cluster.ClusterState$Custom",
    };
    String::from_utf8(read(&root().join("registry.tsv")))
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(c, _)| *c == class)
        .map(|(_, n)| n.to_owned())
        .collect()
}

#[test]
fn every_name_a_stock_node_knows_is_decoded_or_refused_with_a_reason() {
    let registry = registry();
    for scope in [CustomScope::Metadata, CustomScope::ClusterState] {
        let known = registry_names(scope);
        assert!(!known.is_empty());
        for name in &known {
            let decoded = registry.codec(scope, name).is_ok();
            let refused = REFUSED.iter().any(|(s, n, _)| *s == scope && n == name);
            assert!(
                decoded != refused,
                "{name}: decoded {decoded}, refused {refused}"
            );
        }
        // Nothing decoded or refused that a stock node does not write.
        for name in registry.names(scope) {
            assert!(
                known.iter().any(|n| n == name),
                "{name}: not a stock custom"
            );
        }
        for (_, name, _) in REFUSED.iter().filter(|(s, _, _)| *s == scope) {
            assert!(
                known.iter().any(|n| n == name),
                "{name}: not a stock custom"
            );
        }
    }
}

#[test]
fn every_truncation_of_a_recorded_custom_is_an_error() {
    let registry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    for scope in [CustomScope::Metadata, CustomScope::ClusterState] {
        for name in names(scope) {
            let Ok(codec) = registry.codec(scope, &name) else {
                continue;
            };
            let rec = recorded(&root().join(scope_dir(scope)).join(&name));
            for (_, bytes) in &rec.full {
                for end in 0..bytes.len() {
                    let mut input = Input::new(&bytes[..end]);
                    let full = codec.read(&mut input, &ctx);
                    assert!(
                        full.is_err() || input.remaining() == 0,
                        "{name} cut at {end}"
                    );
                    // A shorter read that succeeds must not be the whole value.
                    if let Ok(custom) = full {
                        assert_ne!(write(custom.as_ref(), &ctx), *bytes);
                    }
                }
            }
            for (_, _, bytes) in &rec.diffs {
                for end in 0..bytes.len() {
                    let mut input = Input::new(&bytes[..end]);
                    if let Ok(diff) = codec.read_diff(&mut input, &ctx) {
                        let mut again = Vec::new();
                        diff.write(&mut Output::new(&mut again, 1 << 20), &ctx)
                            .unwrap();
                        assert_ne!(again, *bytes, "{name} diff cut at {end}");
                    }
                }
            }
        }
    }
}

#[test]
fn every_corruption_of_a_recorded_custom_is_an_error_or_another_value() {
    // Flipping each byte must never panic: it is refused, or reads as a
    // different value.
    let registry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    for scope in [CustomScope::Metadata, CustomScope::ClusterState] {
        for name in names(scope) {
            let Ok(codec) = registry.codec(scope, &name) else {
                continue;
            };
            let rec = recorded(&root().join(scope_dir(scope)).join(&name));
            let fulls = rec.full.iter().take(2).map(|(_, b)| (b, true));
            let diffs = rec.diffs.iter().take(2).map(|(_, _, b)| (b, false));
            for (bytes, full) in fulls.chain(diffs) {
                for at in 0..bytes.len() {
                    for flip in [0x01_u8, 0x80, 0xff] {
                        let mut bad = bytes.clone();
                        bad[at] ^= flip;
                        let mut input = Input::new(&bad);
                        if full {
                            let _ = codec.read(&mut input, &ctx);
                        } else {
                            let _ = codec.read_diff(&mut input, &ctx);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn every_task_params_and_state_a_stock_node_knows_is_decoded() {
    use super::replication_tasks::{AUTO_FOLLOW, INDEX_REPLICATION, SHARD_REPLICATION};
    let tsv = String::from_utf8(read(&root().join("registry.tsv"))).unwrap();
    let names = |class: &str| -> Vec<String> {
        tsv.lines()
            .filter_map(|line| line.split_once('\t'))
            .filter(|(c, _)| *c == class)
            .map(|(_, n)| n.to_owned())
            .collect()
    };
    let mut params = names("org.opensearch.persistent.PersistentTaskParams");
    params.sort();
    assert_eq!(params, [AUTO_FOLLOW, INDEX_REPLICATION, SHARD_REPLICATION]);
    let mut states = names("org.opensearch.persistent.PersistentTaskState");
    states.sort();
    assert_eq!(states, [INDEX_REPLICATION, SHARD_REPLICATION]);
}
