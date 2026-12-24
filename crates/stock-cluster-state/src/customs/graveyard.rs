//! `index-graveyard`: the indices deleted recently, which every stock state
//! carries.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/IndexGraveyard.java`
//! at 3.10.0 (`IndexGraveyard`, `Tombstone`, `IndexGraveyardDiff`).

use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::common::{Index, read_list, write_list};
use super::value::{NAMED_DIFF_VERSION, Value, downcast};
use crate::ctx::WireCtx;
use crate::custom::{Custom, CustomCodec, CustomDiff};
use crate::error::StateError;

/// A deleted index and when it was deleted (`Tombstone`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tombstone {
    /// The index.
    pub index: Index,
    /// The delete time, epoch milliseconds.
    pub delete_date_millis: i64,
}

/// A tombstone is at least two empty strings and a long.
const TOMBSTONE_MIN: usize = 10;

impl Tombstone {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            index: Index::read(input)?,
            delete_date_millis: input.long("a tombstone's delete time")?,
        })
    }

    fn write(out: &mut Output<'_>, tombstone: &Self) -> Result<(), StateError> {
        tombstone.index.write(out)?;
        Ok(out.long(tombstone.delete_date_millis)?)
    }
}

fn read_tombstones(input: &mut Input<'_>) -> Result<Vec<Tombstone>, StateError> {
    read_list(input, TOMBSTONE_MIN, "tombstones", Tombstone::read)
}

/// `IndexGraveyard`: tombstones, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Graveyard {
    /// The tombstones, oldest first.
    pub tombstones: Vec<Tombstone>,
}

impl Value for Graveyard {
    const NAME: &'static str = "index-graveyard";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            tombstones: read_tombstones(input)?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_list(out, &self.tombstones, Tombstone::write)
    }
}

/// `IndexGraveyardDiff`: tombstones added at the end, and how many were
/// dropped from the front.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraveyardDiff {
    /// Tombstones added.
    pub added: Vec<Tombstone>,
    /// How many of the oldest were removed.
    pub removed: i32,
}

impl CustomDiff for GraveyardDiff {
    fn minimal_supported_version(&self) -> WireVersion {
        NAMED_DIFF_VERSION
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_list(out, &self.added, Tombstone::write)?;
        Ok(out.vint(self.removed)?)
    }

    fn apply(&self, before: &dyn Custom) -> Result<Box<dyn Custom>, StateError> {
        let before = downcast::<Graveyard>(before)?;
        let removed = usize::try_from(self.removed)
            .ok()
            .and_then(|n| before.tombstones.get(n..))
            .ok_or_else(|| StateError::mismatch("an index graveyard", "removes too many"))?;
        // ALLOC: the graveyard after, bounded by Java's tombstone cap.
        let mut tombstones = Vec::with_capacity(removed.len().saturating_add(self.added.len()));
        tombstones.extend_from_slice(removed);
        tombstones.extend_from_slice(&self.added);
        Ok(Box::new(Graveyard { tombstones }))
    }

    fn clone_diff(&self) -> Box<dyn CustomDiff> {
        Box::new(self.clone())
    }
}

/// Reads the graveyard and its own diff.
pub struct GraveyardCodec;

impl CustomCodec for GraveyardCodec {
    fn name(&self) -> &'static str {
        Graveyard::NAME
    }

    fn read(
        &self,
        input: &mut Input<'_>,
        ctx: &WireCtx<'_>,
    ) -> Result<Box<dyn Custom>, StateError> {
        Ok(Box::new(Graveyard::read(input, ctx)?))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::custom::CustomRegistry;

    fn tombstone(name: &str, at: i64) -> Tombstone {
        Tombstone {
            index: Index {
                name: name.to_owned(),
                uuid: format!("{name}-uuid"),
            },
            delete_date_millis: at,
        }
    }

    #[test]
    fn a_diff_drops_the_oldest_and_appends() {
        let before = Graveyard {
            tombstones: vec![tombstone("a", 1), tombstone("b", 2)],
        };
        let diff = GraveyardDiff {
            added: vec![tombstone("c", 3)],
            removed: 1,
        };
        let after = diff.apply(&before).unwrap();
        let expected = Graveyard {
            tombstones: vec![tombstone("b", 2), tombstone("c", 3)],
        };
        assert!(after.eq_custom(&expected));
    }

    #[test]
    fn a_diff_that_removes_more_than_there_are_is_refused() {
        let before = Graveyard {
            tombstones: vec![tombstone("a", 1)],
        };
        for removed in [2, -1] {
            let diff = GraveyardDiff {
                added: Vec::new(),
                removed,
            };
            assert!(matches!(
                diff.apply(&before),
                Err(StateError::DiffMismatch { .. })
            ));
        }
        let registry = CustomRegistry::empty();
        let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
        let other = super::super::repositories::Repositories::default();
        let diff = GraveyardDiff {
            added: Vec::new(),
            removed: 0,
        };
        assert!(diff.apply(&other).is_err());
        assert_eq!(diff.minimal_supported_version(), NAMED_DIFF_VERSION);
        let mut buf = Vec::new();
        let mut out = Output::new(&mut buf, 64);
        diff.write(&mut out, &ctx).unwrap();
        assert_eq!(buf, [0, 0]);
    }
}
