//! Planning a search over shards from each index's descriptor, read once,
//! instead of opening its shard 0.
//!
//! A search needs an index's shard count (and its routing settings) before
//! it fans out. It took them from shard 0, opened for the purpose: a cold
//! open (descriptor, commit register, opening reads) of a shard the query
//! may never need, one index after another. The plan reads only the
//! descriptor, every index's at once, and hands it to the opens that follow,
//! so a cold shard reads its register and opening files and no second
//! descriptor.
//!
//! What a plan needs of an index, its shape (shard count and routing
//! layout), is fixed for the life of the index's uuid, so the shape read
//! from a descriptor is kept, a few thousand indexes at most: a search whose
//! shard 0 is not open here (routed elsewhere, or refused at the shard
//! limit) plans again without a request.

use std::collections::HashMap;
use std::sync::Arc;

use oss_blob::BlobStore;
use oss_format::Setting;
use oss_reader::{IndexMeta, ReadAhead, RegisterAhead};

use super::open_shard::{open_failure, set_key};
use super::{Answer, SearchService};

/// The most descriptors one plan reads at a time.
const READ_CONCURRENCY: usize = 16;

/// The most index shapes a node keeps; at the bound the kept ones are
/// dropped together and read again from descriptors as searches need them.
const SHAPES_KEPT: usize = 4_096;

/// Where a search learns a moded index's unit layout: its descriptor, through a cache its
/// change stripes confirm, so a split is seen within one window and a search makes no request.
pub trait LayoutSource: Send + Sync {
    /// The layout of `index`: `Some(None)` for an index without a shard mode; `None` when
    /// the descriptor cannot say (gone, an alias, a restore under way): the plan keeps its own.
    fn layout(&self, index: &str) -> Option<Option<Arc<oss_cluster::routing::UnitLayout>>>;
}

/// What a plan read ahead of the opens, by index and by shard.
#[derive(Default)]
pub(crate) struct PlanReads {
    /// Each planned index's descriptor register, for an index not open here.
    descriptors: HashMap<String, Vec<u8>>,
    /// What each descriptor read describes.
    metas: HashMap<String, Arc<IndexMeta>>,
    /// Commit registers read ahead, by index and shard: `None` for an
    /// absent one.
    registers: HashMap<String, HashMap<u32, Option<Vec<u8>>>>,
    /// Cold shards past the search's cap, never opened, and the cap.
    unsearched: HashMap<String, Vec<u32>>,
    budget: usize,
}

impl PlanReads {
    /// What was read ahead for shard `shard` of `index`.
    pub(crate) fn ahead(&self, index: &str, shard: u32) -> ReadAhead<'_> {
        ReadAhead {
            descriptor: self.descriptors.get(index).map(Vec::as_slice),
            register: self
                .registers
                .get(index)
                .and_then(|shards| shards.get(&shard))
                .map(|found| match found {
                    Some(bytes) => RegisterAhead::Value(bytes),
                    None => RegisterAhead::Absent,
                }),
        }
    }

    /// The descriptor register read for `index`, if one was.
    pub(crate) fn descriptor(&self, index: &str) -> Option<&[u8]> {
        self.descriptors.get(index).map(Vec::as_slice)
    }

    /// What the descriptor read for `index` describes, if one was.
    pub(crate) fn meta(&self, index: &str) -> Option<&Arc<IndexMeta>> {
        self.metas.get(index)
    }

    /// Keeps the descriptor register `bytes` read for `index`, which
    /// describes `meta`.
    pub(crate) fn keep_descriptor(
        &mut self,
        index: &str,
        bytes: Vec<u8>,
        meta: impl Into<Arc<IndexMeta>>,
    ) {
        // ALLOC: one name, descriptor and meta an index not open here, at most the search's index cap.
        self.descriptors.insert(index.to_owned(), bytes);
        // ALLOC: as above.
        self.metas.insert(index.to_owned(), meta.into());
    }

    /// Drops what was read ahead for `index`: its descriptor, what it
    /// describes, and its shards' registers.
    pub(crate) fn forget_descriptor(&mut self, index: &str) {
        self.descriptors.remove(index);
        self.metas.remove(index);
        self.registers.remove(index);
    }

    /// Keeps the commit register read for shard `shard` of `index`: `None`
    /// for an absent one.
    pub(crate) fn keep_register(&mut self, index: &str, shard: u32, bytes: Option<Vec<u8>>) {
        // ALLOC: one name an index and one register a judged shard, at most the search's shard cap.
        let shards = self.registers.entry(index.to_owned()).or_default();
        shards.insert(shard, bytes);
    }

    /// Keeps shard `shard` of `index` as past the search's cap of `budget`
    /// cold shards: it answers as failed, never opened.
    pub(crate) fn keep_unsearched(&mut self, index: &str, shard: u32, budget: usize) {
        // ALLOC: one name an index and one number a shard past the cap, at most the search's shard cap.
        self.unsearched
            .entry(index.to_owned())
            .or_default()
            .push(shard);
        self.budget = budget;
    }

    /// The cap shard `shard` of `index` is past, if it is.
    pub(crate) fn unsearched(&self, index: &str, shard: u32) -> Option<usize> {
        self.unsearched
            .get(index)
            .filter(|shards| shards.contains(&shard))
            .map(|_| self.budget)
    }
}

/// What a plan needs of an index: how many shards it has and how routing
/// spreads documents over them. Fixed for the life of the index's uuid.
#[derive(Clone, Debug)]
pub(crate) struct Shape {
    /// `index.number_of_shards`.
    pub(crate) shards: u32,
    /// `index.routing_partition_size`, 1 when unset or unreadable.
    pub(crate) partition: u32,
    /// `index.number_of_routing_shards`, the shard count when unset or
    /// unreadable.
    pub(crate) routing_shards: u32,
    /// The unit layout of an index with a shard mode, which a split
    /// changes: such a shape is never kept.
    pub(crate) layout: Option<Arc<oss_cluster::routing::UnitLayout>>,
}

impl Shape {
    /// The shape of the index `meta` describes.
    pub(crate) fn of(meta: &IndexMeta) -> Self {
        let shards = meta.number_of_shards;
        let setting = |key: &str, default: u32| match meta.settings.get(key) {
            Some(Setting::Value(text)) => text.trim().parse().unwrap_or(default),
            _ => default,
        };
        Self {
            shards,
            partition: setting("index.routing_partition_size", 1),
            routing_shards: setting("index.number_of_routing_shards", shards),
            layout: meta.layout.clone(),
        }
    }
}

/// Index shapes read from descriptors, with the uuid each was read for.
#[derive(Default)]
pub(crate) struct Shapes {
    by_index: HashMap<String, (String, Shape)>,
    /// Where a moded index's live layout is read; none, and an open unit
    /// 0's layout is planned from.
    layouts: Option<Arc<dyn LayoutSource>>,
}

impl Shapes {
    /// The shape kept for `index`.
    fn get(&self, index: &str) -> Option<Shape> {
        self.by_index.get(index).map(|(_, shape)| shape.clone())
    }

    /// Keeps `shape` for `index` of `uuid`, dropping every kept shape first
    /// at the bound.
    fn keep(&mut self, index: &str, uuid: &str, shape: Shape) {
        if shape.layout.is_some() {
            return;
        }
        if self.by_index.len() >= SHAPES_KEPT && !self.by_index.contains_key(index) {
            self.by_index.clear();
        }
        // ALLOC: one name and uuid an index planned cold, at most SHAPES_KEPT.
        self.by_index
            .insert(index.to_owned(), (uuid.to_owned(), shape));
    }

    /// Drops the shape kept for `index` unless it was read for `uuid`: an
    /// open found the index under another uuid, so it was made again.
    pub(crate) fn check(&mut self, index: &str, uuid: &str) {
        if self
            .by_index
            .get(index)
            .is_some_and(|(kept, _)| kept != uuid)
        {
            self.by_index.remove(index);
        }
    }

    /// Drops the shape kept for `index`.
    pub(crate) fn forget(&mut self, index: &str) {
        self.by_index.remove(index);
    }
}

/// An index as a plan sees it: its shape, from an open shard 0, a kept
/// shape, or its descriptor.
pub(crate) struct Planned {
    pub(crate) shape: Shape,
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// The shape of each of `indexes`, in order: an open shard 0's, else a
    /// kept one, else the descriptor's, every missing one read at once and
    /// kept in `reads` for the opens that follow.
    ///
    /// # Errors
    ///
    /// The answer an open of the index's shard 0 would give: 404 for an
    /// index no descriptor names, and the other refusals of a descriptor.
    pub(super) fn plan_indexes(
        &self,
        indexes: &[&str],
        reads: &mut PlanReads,
    ) -> Result<Vec<Planned>, Answer> {
        // ALLOC: one entry an index, at most the search's index cap.
        let mut shapes: Vec<Option<Shape>> = indexes
            .iter()
            .map(|index| {
                // The open set's lock is released before the layout source,
                // which may read a descriptor, is asked.
                let open = self
                    .lock()
                    .peek(&set_key(index, 0))
                    .map(|held| Shape::of(&held.shard.meta));
                open.map(|shape| self.live_layout(index, shape))
                    .or_else(|| self.shapes().get(index))
            })
            .collect();
        // ALLOC: one entry an index not open here.
        let cold: Vec<(usize, &str)> = shapes
            .iter()
            .zip(indexes)
            .enumerate()
            .filter(|(_, (shape, _))| shape.is_none())
            .map(|(at, (_, index))| (at, *index))
            .collect();
        let request = oss_blob::cost::capture();
        let read = oss_coordinator::fanout::run(READ_CONCURRENCY, &cold, |(_, index)| {
            let _scope = oss_blob::cost::enter(request.clone());
            oss_reader::read_descriptor(&self.store, &self.base, index)
                .map_err(|e| open_failure(index, e))?
                .ok_or_else(|| {
                    open_failure(
                        index,
                        oss_reader::ReaderError::Blob(oss_blob::BlobError::NotFound),
                    )
                })
        });
        for ((at, index), outcome) in cold.iter().zip(read) {
            let (bytes, meta) = match outcome {
                Ok(found) => found,
                Err(oss_coordinator::fanout::TaskError::Failed(answer)) => return Err(answer),
                Err(oss_coordinator::fanout::TaskError::Panicked) => {
                    return Err(open_failure(
                        index,
                        oss_reader::ReaderError::Blob(oss_blob::BlobError::Stream(
                            "a descriptor read panicked",
                        )),
                    ));
                }
            };
            let shape = Shape::of(&meta);
            self.shapes().keep(index, &meta.uuid, shape.clone());
            reads.keep_descriptor(index, bytes, meta);
            if let Some(slot) = shapes.get_mut(*at) {
                *slot = Some(shape);
            }
        }
        // Every slot was filled above, or the plan returned early.
        Ok(shapes
            .into_iter()
            .flatten()
            .map(|shape| Planned { shape })
            .collect())
    }

    /// `shape`, read from an open unit 0, with the layout its descriptor
    /// holds now: a split changes the layout after unit 0 opened, and may
    /// retire unit 0 itself.
    fn live_layout(&self, index: &str, mut shape: Shape) -> Shape {
        if shape.layout.is_none() {
            return shape;
        }
        let source = self.shapes().layouts.clone();
        if let Some(Some(layout)) = source.and_then(|source| source.layout(index)) {
            shape.shards = layout.next_unit_id();
            shape.layout = Some(layout);
        }
        shape
    }

    /// Installs where a search learns a moded index's live units, so a plan
    /// never opens a unit a split retired. False when one is installed.
    pub fn set_layout_source(&self, source: Arc<dyn LayoutSource>) -> bool {
        let mut shapes = self.shapes();
        if shapes.layouts.is_some() {
            return false;
        }
        shapes.layouts = Some(source);
        true
    }

    /// The kept index shapes, locked.
    pub(crate) fn shapes(&self) -> std::sync::MutexGuard<'_, Shapes> {
        self.shapes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::{SHAPES_KEPT, Shape, Shapes};

    const ONE: Shape = Shape {
        shards: 3,
        partition: 1,
        routing_shards: 3,
        layout: None,
    };

    #[test]
    fn a_shape_is_kept_until_its_index_is_seen_under_another_uuid() {
        let mut shapes = Shapes::default();
        shapes.keep("a", "u1", ONE.clone());
        shapes.check("a", "u1");
        assert!(shapes.get("a").is_some_and(|s| s.shards == 3));
        shapes.check("a", "u2");
        assert!(shapes.get("a").is_none());
        shapes.keep("a", "u2", ONE);
        shapes.forget("a");
        assert!(shapes.get("a").is_none());
    }

    #[test]
    fn the_kept_shapes_are_dropped_together_at_the_bound() {
        let mut shapes = Shapes::default();
        for n in 0..SHAPES_KEPT {
            shapes.keep(&format!("i{n}"), "u", ONE);
        }
        shapes.keep("i0", "u", ONE);
        assert_eq!(
            shapes.by_index.len(),
            SHAPES_KEPT,
            "a kept index is replaced"
        );
        shapes.keep("new", "u", ONE);
        assert_eq!(shapes.by_index.len(), 1);
        assert!(shapes.get("new").is_some_and(|s| s.shards == 3));
    }
}
