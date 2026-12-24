//! The registry the fixture tests decode with: test codecs for the customs
//! a stock 3.10.0 node puts in every state. The shipped codecs belong to
//! the customs slice (`src/customs/`); these exist so the fixtures decode.

use std::any::Any;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use oss_stock_cluster_state::{
    Custom, CustomCodec, CustomDiff, CustomRegistry, CustomScope, StateError, WireCtx,
};
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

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

/// The customs the recorded states carry.
pub fn registry() -> CustomRegistry {
    let mut registry = CustomRegistry::empty();
    registry
        .register(CustomScope::Metadata, Arc::new(GraveyardCodec))
        .unwrap();
    registry
}

const GRAVEYARD: &str = "index-graveyard";

/// A deleted index (`IndexGraveyard.Tombstone`): name, uuid, delete time.
#[derive(Debug, Clone, PartialEq)]
struct Tombstone(String, String, i64);

impl Tombstone {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self(
            input.string("a tombstone")?,
            input.string("a tombstone")?,
            input.long("a tombstone")?,
        ))
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.0)?;
        out.string(&self.1)?;
        Ok(out.long(self.2)?)
    }
}

fn read_tombstones(input: &mut Input<'_>) -> Result<Vec<Tombstone>, StateError> {
    let count = input.count(10, "tombstones")?;
    (0..count).map(|_| Tombstone::read(input)).collect()
}

fn write_tombstones(out: &mut Output<'_>, tombstones: &[Tombstone]) -> Result<(), StateError> {
    out.count(tombstones.len())?;
    tombstones.iter().try_for_each(|t| t.write(out))
}

/// `IndexGraveyard`: the list of recently deleted indices.
#[derive(Debug, Clone, PartialEq)]
struct Graveyard(Vec<Tombstone>);

impl Custom for Graveyard {
    fn name(&self) -> &str {
        GRAVEYARD
    }
    fn minimal_supported_version(&self) -> WireVersion {
        WireVersion::MIN_COMPAT
    }
    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_tombstones(out, &self.0)
    }
    fn eq_custom(&self, other: &dyn Custom) -> bool {
        other.as_any().downcast_ref::<Self>() == Some(self)
    }
    fn clone_custom(&self) -> Box<dyn Custom> {
        Box::new(self.clone())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `IndexGraveyardDiff`: tombstones added, and how many dropped from the
/// front.
#[derive(Debug, Clone)]
struct GraveyardDiff {
    added: Vec<Tombstone>,
    removed: i32,
}

impl CustomDiff for GraveyardDiff {
    fn minimal_supported_version(&self) -> WireVersion {
        WireVersion::MIN_COMPAT
    }
    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_tombstones(out, &self.added)?;
        Ok(out.vint(self.removed)?)
    }
    fn apply(&self, before: &dyn Custom) -> Result<Box<dyn Custom>, StateError> {
        let before = before
            .as_any()
            .downcast_ref::<Graveyard>()
            .ok_or_else(|| StateError::mismatch("an index graveyard", "not a graveyard"))?;
        let removed = usize::try_from(self.removed)
            .ok()
            .filter(|&n| n <= before.0.len())
            .ok_or_else(|| StateError::mismatch("an index graveyard", "removes too many"))?;
        let mut after = before.0[removed..].to_vec();
        after.extend(self.added.iter().cloned());
        Ok(Box::new(Graveyard(after)))
    }
    fn clone_diff(&self) -> Box<dyn CustomDiff> {
        Box::new(self.clone())
    }
}

struct GraveyardCodec;

impl CustomCodec for GraveyardCodec {
    fn name(&self) -> &'static str {
        GRAVEYARD
    }
    fn read(&self, input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Box<dyn Custom>, StateError> {
        Ok(Box::new(Graveyard(read_tombstones(input)?)))
    }
    fn read_diff(
        &self,
        input: &mut Input<'_>,
        _: &WireCtx<'_>,
    ) -> Result<Box<dyn CustomDiff>, StateError> {
        Ok(Box::new(GraveyardDiff {
            added: read_tombstones(input)?,
            removed: input.vint("removed tombstones")?,
        }))
    }
}
