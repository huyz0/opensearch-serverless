//! The glue every custom shares: a [`Value`] is a custom's model and its
//! wire form in one type, and two generic codecs read it with each of the
//! two diff shapes Java's customs use.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/AbstractNamedDiffable.java`
//! (`CompleteNamedDiff`, the diff of every `AbstractNamedDiffable` custom)
//! and the `*MetadataDiff` classes that wrap one `DiffableUtils.MapDiff` of
//! a string-keyed map whose values are `AbstractDiffable`
//! (`IngestMetadata`, `ScriptMetadata`, `ViewMetadata`...), at 3.10.0.

use std::any::Any;
use std::fmt;
use std::marker::PhantomData;

use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use crate::between::{complete, whole};
use crate::ctx::WireCtx;
use crate::custom::{CompleteCustomDiff, Custom, CustomCodec, CustomDiff};
use crate::diff::{CompleteDiff, MapDiff, MapDiffCodec, read_string_key, write_string_key};
use crate::error::StateError;
use crate::map::Map;

/// A custom's model and wire form.
pub trait Value: Clone + PartialEq + fmt::Debug + Send + Sync + 'static {
    /// Its writeable name (`TYPE`).
    const NAME: &'static str;
    /// `getMinimalSupportedVersion`; Java's default is the current
    /// version's minimum compatible one.
    const MIN_VERSION: WireVersion = WireVersion::MIN_COMPAT;

    /// Reads its fields (`new X(StreamInput)`).
    ///
    /// # Errors
    ///
    /// As the stream reads.
    fn read(input: &mut Input<'_>, ctx: &WireCtx<'_>) -> Result<Self, StateError>;

    /// Writes its fields (`writeTo`).
    ///
    /// # Errors
    ///
    /// As the stream writes.
    fn write(&self, out: &mut Output<'_>, ctx: &WireCtx<'_>) -> Result<(), StateError>;
}

impl<T: Value> Custom for T {
    fn name(&self) -> &str {
        T::NAME
    }

    fn minimal_supported_version(&self) -> WireVersion {
        T::MIN_VERSION
    }

    fn write(&self, out: &mut Output<'_>, ctx: &WireCtx<'_>) -> Result<(), StateError> {
        Value::write(self, out, ctx)
    }

    fn eq_custom(&self, other: &dyn Custom) -> bool {
        other.as_any().downcast_ref::<T>() == Some(self)
    }

    fn clone_custom(&self) -> Box<dyn Custom> {
        Box::new(self.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The version a `NamedDiff` that does not override it reports: 3.10.0's
/// `minimumIndexCompatibilityVersion`, 2.0.0.
pub const NAMED_DIFF_VERSION: WireVersion = WireVersion::from_id(2_000_099);

/// The custom `before` as a `T`, or the mismatch a diff of `T` reports.
///
/// # Errors
///
/// [`StateError::DiffMismatch`] when `before` is another custom.
pub fn downcast<T: Value>(before: &dyn Custom) -> Result<&T, StateError> {
    before
        .as_any()
        .downcast_ref::<T>()
        .ok_or_else(|| StateError::mismatch("a custom", format_args!("not a {}", T::NAME)))
}

/// The codec of an `AbstractNamedDiffable` custom: its diff is the whole
/// value after, or nothing.
pub struct CompleteCodec<T>(PhantomData<fn() -> T>);

impl<T> CompleteCodec<T> {
    /// The codec.
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<T> Default for CompleteCodec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Value> CustomCodec for CompleteCodec<T> {
    fn name(&self) -> &'static str {
        T::NAME
    }

    fn read(
        &self,
        input: &mut Input<'_>,
        ctx: &WireCtx<'_>,
    ) -> Result<Box<dyn Custom>, StateError> {
        Ok(Box::new(T::read(input, ctx)?))
    }

    fn read_diff(
        &self,
        input: &mut Input<'_>,
        ctx: &WireCtx<'_>,
    ) -> Result<Box<dyn CustomDiff>, StateError> {
        Ok(Box::new(CompleteCustomDiff::read(input, ctx, |i, c| {
            Ok(Box::new(T::read(i, c)?))
        })?))
    }

    fn diff(&self, _: &dyn Custom, after: &dyn Custom) -> Result<Box<dyn CustomDiff>, StateError> {
        let after = downcast::<T>(after)?;
        Ok(Box::new(CompleteCustomDiff(Some(Box::new(after.clone())))))
    }
}

/// The codec of a custom whose diff is the whole value after, with no flag
/// before it (a `NamedDiff` that writes the value it was made from).
pub struct WholeCodec<T>(PhantomData<fn() -> T>);

impl<T> WholeCodec<T> {
    /// The codec.
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<T> Default for WholeCodec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Value> CustomCodec for WholeCodec<T> {
    fn name(&self) -> &'static str {
        T::NAME
    }

    fn read(
        &self,
        input: &mut Input<'_>,
        ctx: &WireCtx<'_>,
    ) -> Result<Box<dyn Custom>, StateError> {
        Ok(Box::new(T::read(input, ctx)?))
    }

    fn read_diff(
        &self,
        input: &mut Input<'_>,
        ctx: &WireCtx<'_>,
    ) -> Result<Box<dyn CustomDiff>, StateError> {
        Ok(Box::new(WholeDiff(T::read(input, ctx)?)))
    }

    fn diff(&self, _: &dyn Custom, after: &dyn Custom) -> Result<Box<dyn CustomDiff>, StateError> {
        Ok(Box::new(WholeDiff(downcast::<T>(after)?.clone())))
    }
}

/// A [`WholeCodec`] diff: the value after, whatever came before.
#[derive(Debug, Clone)]
pub struct WholeDiff<T>(pub T);

impl<T: Value> CustomDiff for WholeDiff<T> {
    fn minimal_supported_version(&self) -> WireVersion {
        NAMED_DIFF_VERSION
    }

    fn write(&self, out: &mut Output<'_>, ctx: &WireCtx<'_>) -> Result<(), StateError> {
        self.0.write(out, ctx)
    }

    fn apply(&self, before: &dyn Custom) -> Result<Box<dyn Custom>, StateError> {
        // Java ignores what it applies to; the registry only ever pairs a
        // diff with the custom of its name, so checking it costs nothing.
        downcast::<T>(before)?;
        Ok(Box::new(self.0.clone()))
    }

    fn clone_diff(&self) -> Box<dyn CustomDiff> {
        Box::new(self.clone())
    }
}

/// A custom that is one string-keyed map of `AbstractDiffable` entries,
/// whose diff is that map's diff.
pub trait MapValue: Value {
    /// One entry.
    type Entry: Clone + PartialEq + fmt::Debug + Send + Sync + 'static;

    /// Whether an entry has a diff of its own. When it doesn't (a
    /// `NonDiffableValueSerializer`), a changed entry is an upsert, and a
    /// diff carrying an entry diff is refused, as Java's `readDiff` throws.
    const DIFFABLE: bool = true;

    /// The entries.
    fn entries(&self) -> &Map<String, Self::Entry>;

    /// The custom holding `entries`.
    fn from_entries(entries: Map<String, Self::Entry>) -> Self;

    /// Reads one entry's fields (`new Entry(StreamInput)`).
    ///
    /// # Errors
    ///
    /// As the stream reads.
    fn read_entry(input: &mut Input<'_>) -> Result<Self::Entry, StateError>;

    /// Writes one entry's fields.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    fn write_entry(entry: &Self::Entry, out: &mut Output<'_>) -> Result<(), StateError>;
}

/// The diff of a [`MapValue`]: deletes, complete diffs and upserts by key.
pub struct MapCustomDiff<T: MapValue>(MapDiff<String, T::Entry, CompleteDiff<T::Entry>>);

impl<T: MapValue> fmt::Debug for MapCustomDiff<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple(T::NAME).field(&self.0).finish()
    }
}

impl<T: MapValue> Clone for MapCustomDiff<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

/// How a [`MapCustomDiff`] reads its keys and entries.
struct EntryCodec<T>(PhantomData<fn() -> T>);

impl<T> EntryCodec<T> {
    const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<T: MapValue> MapDiffCodec<String, T::Entry, CompleteDiff<T::Entry>> for EntryCodec<T> {
    fn read_key(&self, input: &mut Input<'_>) -> Result<String, StateError> {
        read_string_key(input)
    }

    fn write_key(&self, out: &mut Output<'_>, key: &String) -> Result<(), StateError> {
        write_string_key(out, key)
    }

    fn read_value(&self, input: &mut Input<'_>, _: &String) -> Result<T::Entry, StateError> {
        T::read_entry(input)
    }

    fn write_value(&self, out: &mut Output<'_>, value: &T::Entry) -> Result<(), StateError> {
        T::write_entry(value, out)
    }

    fn read_diff(
        &self,
        input: &mut Input<'_>,
        _: &String,
    ) -> Result<CompleteDiff<T::Entry>, StateError> {
        if !T::DIFFABLE {
            return Err(StateError::malformed(
                "a custom's entry diff",
                "its entries are never diffed",
            ));
        }
        CompleteDiff::read(input, T::read_entry)
    }

    fn write_diff(
        &self,
        out: &mut Output<'_>,
        diff: &CompleteDiff<T::Entry>,
    ) -> Result<(), StateError> {
        diff.write(out, |o, entry| T::write_entry(entry, o))
    }

    fn apply(
        &self,
        diff: &CompleteDiff<T::Entry>,
        before: Option<&T::Entry>,
    ) -> Result<T::Entry, StateError> {
        match (&diff.0, before) {
            (Some(after), _) => Ok(after.clone()),
            (None, Some(before)) => Ok(before.clone()),
            (None, None) => Err(StateError::mismatch(
                "a custom's entry",
                format_args!("{} keeps an entry it does not have", T::NAME),
            )),
        }
    }
}

impl<T: MapValue> CustomDiff for MapCustomDiff<T> {
    fn minimal_supported_version(&self) -> WireVersion {
        NAMED_DIFF_VERSION
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        self.0.write(out, &EntryCodec::<T>::new())
    }

    fn apply(&self, before: &dyn Custom) -> Result<Box<dyn Custom>, StateError> {
        let before = downcast::<T>(before)?;
        let after = self.0.apply(before.entries(), &EntryCodec::<T>::new())?;
        Ok(Box::new(T::from_entries(after)))
    }

    fn clone_diff(&self) -> Box<dyn CustomDiff> {
        Box::new(self.clone())
    }
}

/// The codec of a [`MapValue`].
pub struct MapCodec<T>(PhantomData<fn() -> T>);

impl<T> MapCodec<T> {
    /// The codec.
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<T> Default for MapCodec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: MapValue> CustomCodec for MapCodec<T> {
    fn name(&self) -> &'static str {
        T::NAME
    }

    fn read(
        &self,
        input: &mut Input<'_>,
        ctx: &WireCtx<'_>,
    ) -> Result<Box<dyn Custom>, StateError> {
        Ok(Box::new(T::read(input, ctx)?))
    }

    fn read_diff(
        &self,
        input: &mut Input<'_>,
        _: &WireCtx<'_>,
    ) -> Result<Box<dyn CustomDiff>, StateError> {
        let diff = MapDiff::read(input, &EntryCodec::<T>::new())?;
        Ok(Box::new(MapCustomDiff::<T>(diff)))
    }

    fn diff(
        &self,
        before: &dyn Custom,
        after: &dyn Custom,
    ) -> Result<Box<dyn CustomDiff>, StateError> {
        let (before, after) = (downcast::<T>(before)?, downcast::<T>(after)?);
        let diff = MapDiff::between(before.entries(), after.entries(), |b, a| {
            if T::DIFFABLE {
                complete(b, a)
            } else {
                whole(b, a)
            }
        });
        Ok(Box::new(MapCustomDiff::<T>(diff)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::customs::pipelines::{Pipeline, StoredScripts};
    use crate::customs::workload::{WorkloadGroup, WorkloadGroups};

    fn pipeline(id: &str) -> Pipeline {
        Pipeline {
            id: id.to_owned(),
            config: b"{}".to_vec(),
            media_type: "application/json".to_owned(),
        }
    }

    type IngestDiff = MapCustomDiff<crate::customs::pipelines::IngestPipelines>;

    #[test]
    fn an_entry_kept_unchanged_is_the_one_before_and_one_missing_is_refused() {
        use crate::customs::pipelines::IngestPipelines;
        let before = IngestPipelines {
            pipelines: [("p".to_owned(), pipeline("p"))].into_iter().collect(),
        };
        let keep: IngestDiff = MapCustomDiff(MapDiff {
            deletes: Vec::new(),
            diffs: vec![("p".to_owned(), CompleteDiff(None))],
            upserts: Vec::new(),
        });
        assert!(keep.apply(&before).unwrap().eq_custom(&before));
        assert!(format!("{keep:?}").starts_with("ingest"));
        assert_eq!(keep.minimal_supported_version(), NAMED_DIFF_VERSION);
        let missing: IngestDiff = MapCustomDiff(MapDiff {
            deletes: Vec::new(),
            diffs: vec![("q".to_owned(), CompleteDiff(None))],
            upserts: Vec::new(),
        });
        assert!(matches!(
            missing.apply(&before),
            Err(StateError::DiffMismatch { .. })
        ));
        assert!(matches!(
            keep.apply(&StoredScripts::default()),
            Err(StateError::DiffMismatch { .. })
        ));
    }

    #[test]
    fn a_whole_custom_diffs_as_the_custom_after() {
        use crate::customs::replication::BulkReplication;
        let codec = WholeCodec::<BulkReplication>::new();
        let (before, after) = (
            BulkReplication { task: None },
            BulkReplication { task: None },
        );
        let diff = codec.diff(&before, &after).unwrap();
        assert!(diff.apply(&before).unwrap().eq_custom(&after));
        assert!(codec.diff(&StoredScripts::default(), &after).is_ok());
        assert!(codec.diff(&before, &StoredScripts::default()).is_err());
    }

    #[test]
    fn codecs_default_to_new() {
        assert_eq!(
            CompleteCodec::<StoredScripts>::default().name(),
            "stored_scripts"
        );
        assert_eq!(
            MapCodec::<StoredScripts>::default().name(),
            "stored_scripts"
        );
    }

    #[test]
    fn a_workload_group_without_limits_or_settings_round_trips() {
        let group = WorkloadGroup {
            name: "g".to_owned(),
            id: "gid".to_owned(),
            resource_limits: crate::map::Map::new(),
            resiliency_mode: None,
            settings: None,
            throttling: None,
            updated_at_millis: 1,
        };
        let groups = WorkloadGroups {
            groups: [("gid".to_owned(), group)].into_iter().collect(),
        };
        let registry = crate::custom::CustomRegistry::empty();
        let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
        let mut buf = Vec::new();
        Value::write(&groups, &mut Output::new(&mut buf, 256), &ctx).unwrap();
        let mut input = Input::new(&buf);
        assert_eq!(WorkloadGroups::read(&mut input, &ctx).unwrap(), groups);
        assert_eq!(input.remaining(), 0);
    }
}
